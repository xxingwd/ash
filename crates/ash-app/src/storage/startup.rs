//! Recover execution state and seed the writer's session registry after database preflight.

use super::{commit_staged, db, id, query, Result, Store};
use crate::{session::SessionOwner, session_publication::BranchScope};
#[cfg(test)]
use crate::{session_publication::OpeningWatch, Session};
use ash_core::AppError;
#[cfg(test)]
use ash_core::{ItemId, SessionId};
use rusqlite::{Connection, OptionalExtension, Transaction};
use std::sync::Arc;

impl Store {
    /// Run after schema validation and before admitting App work.
    /// Repeated calls on this writer never reseed live owners or rerun recovery.
    #[cfg(test)]
    pub(crate) async fn initialize_sessions(&self) -> Result<()> {
        self.initialize_owners(None).await.map(drop)
    }

    pub(crate) async fn initialize_host(&self, route: Arc<str>) -> Result<Vec<BranchScope>> {
        self.initialize_owners(Some(route)).await
    }

    async fn initialize_owners(&self, route: Option<Arc<str>>) -> Result<Vec<BranchScope>> {
        let control = self.control.clone();
        self.writer_call(move |c, owners| {
            let flags = control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            owners.initialize(c, route)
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

fn stage_boot(tx: &Transaction<'_>, text_summaries: bool) -> Result<Vec<BranchScope>> {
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
    Ok(scopes)
}

pub(super) fn boot(c: &mut Connection, host: bool) -> Result<Vec<BranchScope>> {
    let tx = c.transaction().map_err(db)?;
    let staged = (|| {
        if host {
            super::schedules::recover_in(&tx)?;
        }
        stage_boot(&tx, host)
    })();
    commit_staged(tx, staged)
}

#[cfg(test)]
#[path = "startup_tests.rs"]
mod tests;
