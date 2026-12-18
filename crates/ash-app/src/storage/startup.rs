//! Recover execution state and seed the writer's session registry after database preflight.

use super::{commit_staged, db, id, query, LiveControl, Result, Store};
use crate::{
    session::SessionOwner,
    session_publication::{BranchScope, CatalogPublication, SessionSummary, TaskSummary},
};
#[cfg(test)]
use crate::{session_publication::OpeningWatch, Session};
#[cfg(test)]
use ash_core::ItemId;
use ash_core::{AppError, SessionId};
use rusqlite::{Connection, OptionalExtension, Transaction};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
};

#[derive(Default)]
pub(super) struct Owners {
    sessions: Option<Sessions>,
    catalog: Option<CatalogPublication>,
}

pub(super) struct Sessions {
    pub(super) active: HashMap<SessionId, SessionOwner>,
    pub(super) changes: BTreeMap<SessionId, Arc<SessionSummary>>,
    pub(super) member_roots: BTreeSet<SessionId>,
    recent: HashMap<SessionId, Arc<[TaskSummary]>>,
    route: Option<Arc<str>>,
}

impl Sessions {
    pub(super) fn load(&mut self, c: &Connection, scope: BranchScope) -> Result<&mut SessionOwner> {
        let owner = match self.active.entry(scope.session_id) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let mut owner = SessionOwner::load_text_in(c, scope, self.route.is_some())?;
                if let Some(tasks) = self.recent.remove(&scope.session_id) {
                    owner.publication.restore_tasks(tasks);
                }
                entry.insert(owner)
            }
        };
        owner.check_scope(scope)?;
        Ok(owner)
    }

    pub(super) fn load_id(&mut self, c: &Connection, id: SessionId) -> Result<&mut SessionOwner> {
        if self.active.contains_key(&id) {
            return self
                .active
                .get_mut(&id)
                .ok_or(AppError::StorageUnavailable.into());
        }
        let branch_id = c
            .query_row(
                "SELECT selected_branch_id FROM sessions WHERE id=?1",
                [id.to_string()],
                |row| super::id(row, "selected_branch_id"),
            )
            .optional()
            .map_err(db)?
            .ok_or(AppError::NotFound)?;
        self.load(
            c,
            BranchScope {
                session_id: id,
                branch_id,
            },
        )
    }

    pub(super) fn remove(&mut self, id: &SessionId) -> Option<SessionOwner> {
        self.recent.remove(id);
        self.active.remove(id)
    }

    fn flush_sessions(&mut self, changes: &BTreeMap<SessionId, Arc<SessionSummary>>) {
        self.active.retain(|&id, owner| {
            if !changes.is_empty() {
                owner.publication.update_members(changes);
            }
            owner.publication.flush_detail();
            if owner.publication.retain_live() {
                return true;
            }
            let tasks = owner.publication.tasks();
            if !tasks.is_empty() {
                self.recent.insert(id, tasks);
            }
            false
        });
    }
}

impl Owners {
    pub(super) fn flush(&mut self, c: &Connection, control: &parking_lot::RwLock<LiveControl>) {
        let Some(owners) = &mut self.sessions else {
            return;
        };
        let (Some(catalog), Some(route)) = (&mut self.catalog, &owners.route) else {
            return;
        };
        let mut changes = std::mem::take(&mut owners.changes);
        for owner in owners.active.values() {
            if owner.publication.check_valid().is_err() {
                catalog.invalidate();
            } else if let Some(summary) = owner.publication.pending_summary() {
                changes.insert(summary.session.id, summary.clone());
            }
        }
        catalog.flush(&changes);
        if !owners.member_roots.is_empty() {
            let flags = control.read();
            changes.retain(|_, row| !owners.member_roots.contains(&row.session.root_id));
            for root in std::mem::take(&mut owners.member_roots) {
                if let Err(error) =
                    super::members::refresh(c, &mut owners.active, root, route, &flags)
                {
                    catalog.invalidate();
                    tracing::error!(%root, %error, "cannot refresh collaboration members");
                }
            }
        }
        owners.flush_sessions(&changes);
    }

    pub(super) fn sessions(&mut self) -> Result<&mut Sessions> {
        self.sessions
            .as_mut()
            .ok_or(AppError::StorageUnavailable.into())
    }
    pub(super) fn route(&self) -> Option<Arc<str>> {
        self.sessions.as_ref()?.route.clone()
    }
    pub(super) fn catalog(&mut self) -> Result<&mut CatalogPublication> {
        self.catalog
            .as_mut()
            .ok_or(AppError::StorageUnavailable.into())
    }

    pub(super) fn sessions_and_catalog(
        &mut self,
    ) -> Result<(&mut Sessions, &mut CatalogPublication)> {
        self.sessions
            .as_mut()
            .zip(self.catalog.as_mut())
            .ok_or(AppError::StorageUnavailable.into())
    }
}

impl Store {
    /// Run after schema validation and before admitting App work.
    /// Repeated calls on this writer never reseed live owners or rerun recovery.
    #[cfg(test)]
    pub(crate) async fn initialize_sessions(&self) -> Result<()> {
        self.initialize_owners(None).await
    }

    pub(crate) async fn initialize_host(&self, route: Arc<str>) -> Result<()> {
        self.initialize_owners(Some(route)).await
    }

    async fn initialize_owners(&self, route: Option<Arc<str>>) -> Result<()> {
        let control = self.control.clone();
        self.writer_call(move |c, owners| {
            let flags = control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            if owners.sessions.is_none() {
                owners.sessions = Some(boot(c, route.as_deref())?);
                owners.catalog = route.map(|_| CatalogPublication::new());
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn with_session<T: Send + 'static>(
        &self,
        scope: BranchScope,
        work: impl FnOnce(&mut Connection, &mut SessionOwner) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.writer_call(move |c, owners| {
            let owner = owners.sessions()?.load(c, scope)?;
            work(c, owner)
        })
        .await
    }

    /// The App authorizes the caller before handing off this selected scope.
    #[cfg(test)]
    pub(crate) async fn open_session(&self, scope: BranchScope) -> Result<OpeningWatch> {
        let control = self.control.clone();
        self.with_session(scope, move |c, owner| {
            let flags = control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            owner.open(c, scope)
        })
        .await
    }

    /// Explicit user Followup ingress can create a new grant, never an ACK
    /// replay. App provides current product/authorization policy on the writer.
    #[cfg(test)]
    pub(crate) async fn submit_followup(
        &self,
        session: Session,
        item: ItemId,
        text: String,
        authorize: impl FnOnce(&Connection, &Session) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        let control = self.control.clone();
        let scope = BranchScope {
            session_id: session.id,
            branch_id: session.selected_branch_id,
        };
        self.with_session(scope, move |c, owner| {
            let flags = control.read();
            if flags.is_stopping(&session) {
                return Err(AppError::Busy.into());
            }
            if session.archived {
                return Err(AppError::Forbidden.into());
            }
            authorize(c, &session)?;
            owner.send_text(c, scope, item, ash_core::InputMode::Followup, &text)
        })
        .await
    }
}

fn stage_boot(tx: &Transaction<'_>, text_summaries: bool) -> Result<()> {
    let scopes = query(
        tx,
        "SELECT id, selected_branch_id FROM sessions WHERE execution_id IS NOT NULL ORDER BY id",
        [],
        |row| {
            Ok(BranchScope {
                session_id: id(row, "id")?,
                branch_id: id(row, "selected_branch_id")?,
            })
        },
    )?;
    tx.execute(
        "UPDATE sessions SET dispatch_state='idle' WHERE dispatch_state IN ('queued','resume')",
        [],
    )
    .map_err(db)?;
    for &scope in &scopes {
        let parent = if text_summaries {
            tx.query_row(
                "SELECT p.id,p.selected_branch_id FROM flat_agent_creations a
                 JOIN sessions s ON s.id=a.child_id AND s.parent_id=a.parent_id AND s.root_id=a.parent_id
                 JOIN sessions p ON p.id=a.parent_id AND p.parent_id IS NULL
                 WHERE s.id=?1 AND s.execution_id IS NOT NULL AND NOT p.archived",
                [scope.session_id.to_string()],
                |row| Ok(BranchScope { session_id: id(row,"id")?, branch_id: id(row,"selected_branch_id")? }),
            ).optional().map_err(db)?
        } else {
            None
        };
        SessionOwner::recover_in(tx, scope, parent)?;
    }
    Ok(())
}

fn boot(c: &mut Connection, route: Option<&str>) -> Result<Sessions> {
    let tx = c.transaction().map_err(db)?;
    let staged = (|| {
        if route.is_some() {
            super::schedules::recover_in(&tx)?;
        }
        stage_boot(&tx, route.is_some())?;
        Ok(Sessions {
            active: HashMap::new(),
            recent: HashMap::new(),
            changes: BTreeMap::new(),
            member_roots: BTreeSet::new(),
            route: route.map(Arc::from),
        })
    })();
    commit_staged(tx, staged)
}

#[cfg(test)]
#[path = "startup_tests.rs"]
mod tests;
