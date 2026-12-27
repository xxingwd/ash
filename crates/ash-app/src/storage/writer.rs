//! Single writer for SQLite commits, watch registration and ordered delivery.
use super::{catalog, db, LiveControl, Result, Store};
use crate::{
    session::SessionOwner,
    session_publication::{BranchScope, CatalogPublication, SessionSummary, TaskSummary},
};
use ash_core::{AppError, SessionId};
use rusqlite::{Connection, OptionalExtension};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::Arc,
};
use tokio::sync::{mpsc, oneshot};

type Work = Box<dyn FnOnce(&mut Connection, &mut Writer) + Send>;
pub(super) enum Job {
    Run(Work),
    OpenCatalog {
        store: Box<Store>,
        runtime: tokio::runtime::Handle,
        reply: catalog::Reply,
    },
    Close(oneshot::Sender<()>),
}
pub(super) fn run_jobs(
    connection: &mut Connection,
    mut receiver: mpsc::Receiver<Job>,
) -> Option<oneshot::Sender<()>> {
    let mut writer = Writer::default();
    let mut next = None;
    loop {
        match next.take().or_else(|| receiver.blocking_recv()) {
            Some(Job::OpenCatalog {
                store,
                runtime,
                reply,
            }) => {
                // Never pass an intervening write or wait for more opens.
                let mut replies = vec![reply];
                for _ in 0..receiver.len() {
                    let Ok(job) = receiver.try_recv() else { break };
                    let Job::OpenCatalog { reply, .. } = job else {
                        next = Some(job);
                        break;
                    };
                    replies.push(reply);
                }
                catalog::open(connection, &mut writer, &store, runtime, replies);
                writer.flush(connection, &store.control);
            }
            Some(Job::Run(work)) => {
                work(connection, &mut writer);
                if !connection.is_autocommit() {
                    return None;
                }
            }
            Some(Job::Close(reply)) => return Some(reply),
            None => return None,
        }
    }
}

#[derive(Default)]
pub(super) struct Writer {
    sessions: Option<Sessions>,
    catalog: Option<CatalogPublication>,
}

// Finished jobs are a process-local display history. Running jobs stay live.
const RECENT_SESSIONS: usize = 128;

#[derive(Default)]
struct RecentJobs(VecDeque<(SessionId, Arc<[TaskSummary]>)>);

impl RecentJobs {
    fn take(&mut self, id: &SessionId) -> Option<Arc<[TaskSummary]>> {
        let index = self.0.iter().position(|(session, _)| session == id)?;
        self.0.remove(index).map(|(_, tasks)| tasks)
    }

    fn remember(&mut self, id: SessionId, tasks: Arc<[TaskSummary]>) {
        if self.0.len() == RECENT_SESSIONS {
            self.0.pop_front();
        }
        self.0.push_back((id, tasks));
    }
}

#[derive(Default)]
pub(super) struct Sessions {
    pub(super) active: HashMap<SessionId, SessionOwner>,
    pub(super) changes: BTreeMap<SessionId, Arc<SessionSummary>>,
    pub(super) member_roots: BTreeSet<SessionId>,
    recent: RecentJobs,
    scripts: HashMap<SessionId, (ash_core::BranchId, ash_agent::engine::ScriptStore)>,
    pub(super) route: Option<Arc<str>>,
    pub(super) project_reports: Vec<&'static str>,
}

impl Sessions {
    pub(super) fn load(&mut self, c: &Connection, scope: BranchScope) -> Result<&mut SessionOwner> {
        let text_summaries = self.route.is_some();
        self.load_with(scope, || {
            SessionOwner::load_text_in(c, scope, text_summaries)
        })
    }

    pub(super) fn load_with(
        &mut self,
        scope: BranchScope,
        load: impl FnOnce() -> Result<SessionOwner>,
    ) -> Result<&mut SessionOwner> {
        let owner = match self.active.entry(scope.session_id) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let mut owner = load()?;
                if let Some((branch, store)) = self.scripts.remove(&scope.session_id) {
                    if branch == scope.branch_id {
                        owner.script_store = store;
                    }
                }
                if let Some(tasks) = self.recent.take(&scope.session_id) {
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
        self.scripts.remove(id);
        self.recent.take(id);
        self.active.remove(id)
    }

    fn flush(&mut self, changes: &BTreeMap<SessionId, Arc<SessionSummary>>) {
        self.active.retain(|&id, owner| {
            if !changes.is_empty() {
                owner.publication.update_members(changes);
            }
            owner.publication.flush_detail();
            if owner.publication.retain_live() {
                return true;
            }
            if !owner.script_store.is_empty() {
                self.scripts.insert(
                    id,
                    (
                        owner.publication.scope().branch_id,
                        owner.script_store.clone(),
                    ),
                );
            }
            let tasks = owner.publication.tasks();
            if !tasks.is_empty() {
                self.recent.remember(id, tasks);
            }
            false
        });
    }
}

impl Writer {
    pub(super) fn initialize(
        &mut self,
        c: &mut Connection,
        route: Option<Arc<str>>,
        project_reports: Vec<&'static str>,
    ) -> Result<Vec<super::PendingIdle>> {
        if self.sessions.is_some() {
            return Ok(vec![]);
        }
        let recovered = super::startup::boot(c, route.is_some(), &project_reports)?;
        self.catalog = route.as_ref().map(|_| CatalogPublication::new());
        self.sessions = Some(Sessions {
            route,
            project_reports,
            ..Sessions::default()
        });
        Ok(recovered)
    }

    fn flush(&mut self, c: &Connection, control: &parking_lot::RwLock<LiveControl>) {
        let Some(owners) = &mut self.sessions else {
            return;
        };
        let (Some(catalog), Some(route)) = (&mut self.catalog, &owners.route) else {
            return;
        };
        // Only active sessions can have pending events. Cold edits and newly
        // created sessions already supplied their summaries at commit.
        let mut changes = std::mem::take(&mut owners.changes);
        for owner in owners.active.values() {
            if owner.publication.check_valid().is_err() {
                catalog.invalidate();
            } else if let Some(summary) = owner.publication.pending_summary() {
                changes.insert(summary.session.id, summary.clone());
            }
        }
        catalog.flush(&mut changes);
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
        owners.flush(&changes);
    }

    pub(super) fn sessions(&mut self) -> Result<&mut Sessions> {
        self.sessions
            .as_mut()
            .ok_or(AppError::StorageUnavailable.into())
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
    pub(super) async fn writer_call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection, &mut Writer) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, result) = oneshot::channel();
        let control = self.control.clone();
        self.sender
            .send(Job::Run(Box::new(move |connection, owners| {
                let outcome = work(connection, owners);
                let outcome = if connection.is_autocommit() {
                    owners.flush(connection, &control);
                    outcome
                } else {
                    Err(AppError::OutcomeUnknown.into())
                };
                let _ = reply.send(outcome);
            })))
            .await
            .map_err(|_| AppError::StorageUnavailable)?;
        result.await.map_err(|_| AppError::StorageUnavailable)?
    }
    pub(super) fn release_on_drop<E>(&self, watch: &mut crate::session_publication::Watch<E>) {
        let sender = self.sender.downgrade();
        let control = self.control.clone();
        watch.on_drop(move || {
            if let Some(sender) = sender.upgrade() {
                // A full writer queue already guarantees another cleanup pass.
                let _ = sender.try_send(Job::Run(Box::new(move |c, owners| {
                    owners.flush(c, &control)
                })));
            }
        });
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
}

#[test]
fn idle_job_history_keeps_only_the_most_recent_sessions() {
    let mut jobs = RecentJobs::default();
    let ids: Vec<_> = (0..=RECENT_SESSIONS).map(|_| SessionId::new()).collect();
    for &id in &ids {
        jobs.remember(id, Arc::from([]));
    }
    assert!(jobs.take(&ids[0]).is_none());
    assert!(jobs.take(&ids[1]).is_some());
    assert!(jobs.take(&ids[1]).is_none());
    assert!(jobs.take(&ids[RECENT_SESSIONS]).is_some());
}
