mod bots;
mod branch_order;
mod collaboration_reads;
mod creation_source;
pub(crate) use collaboration_reads::CollaborationQuery;
mod debug_reads;
mod dispatch;
pub(crate) use dispatch::DispatchClaim;
pub(crate) use dispatch::DispatchState;
mod goals;
#[cfg(test)]
mod images;
pub(crate) mod timeline;
pub(crate) mod turn_reads;

mod history_api;
pub(crate) use history_api::CompactionClaim;
mod operations;
pub(crate) use operations::ToolChild;
mod read_api;
pub(crate) use read_api::check_detail_size;
#[cfg(test)]
pub(crate) use read_api::{capture_history_preview, overlay_history_preview};
mod requests;
mod schedules;
pub mod transactions;
#[path = "turn_storage.rs"]
pub(crate) mod turns;
mod workspaces;
use crate::{Project, Session, SessionArchiveTarget};
use ash_core::{AppError, AshError, BranchId, Input, ProjectId, SessionId, Usage};
#[cfg(test)]
pub(crate) use requests::AgentCreation;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{de::DeserializeOwned, Serialize};
use std::{collections::HashSet, path::Path, sync::Arc, thread};
use tokio::sync::{mpsc, oneshot, RwLock};
pub(crate) type Result<T> = std::result::Result<T, AshError>;
fn db(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> AshError {
    AshError::Storage(error.into())
}
pub(crate) fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}
pub(crate) fn encode(value: &impl Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(db)
}
fn decode<T: DeserializeOwned>(value: String) -> rusqlite::Result<T> {
    serde_json::from_str(&value).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}
fn id<T: std::str::FromStr>(row: &Row<'_>, column: &str) -> rusqlite::Result<T>
where
    T::Err: std::error::Error + Send + Sync + 'static,
{
    row.get::<_, String>(column)?.parse().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}
fn optional_id<T: std::str::FromStr>(row: &Row<'_>, column: &str) -> rusqlite::Result<Option<T>>
where
    T::Err: std::error::Error + Send + Sync + 'static,
{
    row.get::<_, Option<String>>(column)?
        .map(|v| {
            v.parse().map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })
        })
        .transpose()
}
fn natural(row: &Row<'_>, column: &str) -> rusqlite::Result<u64> {
    let value: i64 = row.get(column)?;
    value.try_into().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Integer, Box::new(e))
    })
}
fn integer(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(db)
}
fn project(row: &Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: id(row, "id")?,
        directory: row.get::<_, String>("directory")?.into(),
        name: row.get("name")?,
        archived: row.get("archived")?,
    })
}
fn session(row: &Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: id(row, "id")?,
        project_id: id(row, "project_id")?,
        parent_id: optional_id(row, "parent_id")?,
        root_id: id(row, "root_id")?,
        selected_branch_id: id(row, "selected_branch_id")?,
        name: row.get("name")?,
        title: row.get("title")?,
        config: decode(row.get("config")?)?,
        archived: row.get("archived")?,
        revision: natural(row, "revision")?,
        origin: row
            .get::<_, Option<String>>("origin")?
            .map(decode)
            .transpose()?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}
type Work = Box<dyn FnOnce(&mut Connection) + Send>;
enum Job {
    Run(Work),
    Close(oneshot::Sender<()>),
}
#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum StartPermission {
    Queued,
    Resume,
}
/// Volatile barriers only; durable dispatch admission remains in SQLite.
#[derive(Default, Clone)]
pub(crate) struct LiveControl {
    pub(crate) scopes: HashSet<SessionId>,
    pub(crate) branches: HashSet<SessionId>,
    pub(crate) pending_stops: HashSet<SessionId>,
    pub(crate) stop_settled: std::collections::HashMap<SessionId, StopCompletion>,
    pub(crate) shutdown: bool,
}
impl LiveControl {
    pub(crate) fn is_stopping(&self, session: &Session) -> bool {
        self.shutdown
            || self.branches.contains(&session.id)
            || self.scopes.contains(&session.id)
            || self.scopes.contains(&session.root_id)
    }
}
#[derive(Clone, Default)]
pub(crate) struct StopCompletion {
    pub(crate) settled: ash_core::CancellationToken,
    host_interrupt: Option<crate::OperationId>,
}

type ToolInterrupts =
    std::collections::HashMap<ash_core::ItemId, (SessionId, ash_core::CancellationToken)>;

#[derive(Clone, Default)]
struct ExecutionSignals {
    cancel: ash_core::CancellationToken,
    retired: ash_core::CancellationToken,
    tool_interrupts: Arc<parking_lot::Mutex<ToolInterrupts>>,
}

pub(crate) struct PendingDeletion {
    root: SessionId,
    pub(crate) reply: oneshot::Sender<Result<()>>,
}

#[derive(Clone)]
pub(crate) struct Store {
    sender: mpsc::Sender<Job>,
    pub(crate) input_changes: Arc<dispatch::InputChanges>,
    pub(crate) drain_waits: Arc<dispatch::DrainWaits>,
    pub(crate) pending_host_waits: Arc<parking_lot::Mutex<Vec<crate::waiting::HostWaitRequest>>>,
    pub(crate) schedule_tokens:
        Arc<parking_lot::Mutex<std::collections::HashMap<uuid::Uuid, ash_core::CancellationToken>>>,
    pub(crate) observers: Arc<parking_lot::Mutex<crate::observation::Registry>>,
    executions:
        Arc<parking_lot::Mutex<std::collections::HashMap<ash_core::TurnId, ExecutionSignals>>>,
    pub(crate) shutdown: ash_core::CancellationToken,
    pub(crate) active_parts: Arc<parking_lot::RwLock<crate::active_parts::LiveParts>>,
    pub(crate) control: Arc<parking_lot::RwLock<LiveControl>>,
    pub(crate) pending_deletions:
        Arc<parking_lot::Mutex<std::collections::HashMap<SessionId, PendingDeletion>>>,
    pub(crate) goal_drivers: Arc<parking_lot::Mutex<crate::goal_driver::GoalDrivers>>,
    #[cfg(target_os = "linux")]
    pub(crate) agent_terminals: crate::agent_terminal::AgentTerminalSessions,
    pub(crate) reservations: Arc<
        parking_lot::Mutex<
            std::collections::HashMap<SessionId, crate::runtime::SharedReservations>,
        >,
    >,
    directory: Arc<RwLock<Option<ash_migrate::LockedDirectory>>>,
    pub(crate) model_save: Arc<tokio::sync::Mutex<()>>,
}
pub(crate) fn update_session_in(
    tx: &rusqlite::Transaction<'_>,
    value: &Session,
    expected: u64,
) -> Result<()> {
    let previous = get_session(tx, value.id)?;
    if previous.config.model != value.config.model {
        for branch in branch_records(tx, value.id)? {
            let floor = branch.head.map(|head| match head {
                ash_core::TurnHead::Running { turn_id }
                | ash_core::TurnHead::Fixed {
                    cursor: ash_core::TurnCursor::EndOfTurn { turn_id },
                } => ash_core::ProviderBoundary::ThroughTurn { turn_id },
                ash_core::TurnHead::Fixed {
                    cursor: ash_core::TurnCursor::ThroughItem { turn_id, item_id },
                } => ash_core::ProviderBoundary::ThroughItem { turn_id, item_id },
            });
            tx.execute(
                "UPDATE branches SET provider_floor=?2 WHERE id=?1",
                params![
                    branch.id.to_string(),
                    floor.as_ref().map(encode).transpose()?
                ],
            )
            .map_err(db)?;
        }
    }
    let changed = tx.execute("UPDATE sessions SET config=?2,archived=?3,title=?4,revision=revision+1 WHERE id=?1 AND revision=?5", params![value.id.to_string(), encode(&value.config)?, value.archived, value.title, integer(expected)?]).map_err(db)?;
    if changed != 1 {
        return Err(AppError::Conflict.into());
    }
    Ok(())
}
fn resolve_session_model_in(
    tx: &rusqlite::Transaction<'_>,
    mut session: Session,
    is_bot: bool,
    catalog: &crate::models::SharedCatalog,
) -> Result<(Session, Arc<crate::Models>)> {
    let catalog = catalog.read();
    let desired = if is_bot {
        bots::model_override(tx, session.id)?.unwrap_or_else(|| catalog.selected.clone())
    } else {
        session.config.model.as_str().to_owned()
    };
    let selected = if catalog.models.context_window(&desired).is_ok() {
        desired
    } else {
        catalog.selected.clone()
    };
    if session.config.model.as_str() != selected {
        session.config.model = ash_core::ModelId::new(selected);
        update_session_in(tx, &session, session.revision)?;
        session = get_session(tx, session.id)?;
    }
    Ok((session, catalog.models.clone()))
}

fn set_session_archived_in(
    tx: &rusqlite::Transaction<'_>,
    id: SessionId,
    archived: bool,
    expected: u64,
) -> Result<u64> {
    let revision = tx.query_row(
        "UPDATE sessions SET archived=?2,revision=revision+1,dispatch_state=CASE WHEN ?2 AND dispatch_state IN ('queued','resume') THEN 'idle' ELSE dispatch_state END WHERE id=?1 AND revision=?3 RETURNING revision",
        params![id.to_string(), archived, integer(expected)?],
        |row| natural(row, "revision"),
    )
    .optional()
    .map_err(db)?
    .ok_or(AppError::Conflict)?;
    Ok(revision)
}
fn recover_database(mut connection: Connection) -> Result<Connection> {
    connection
        .busy_timeout(std::time::Duration::from_secs(2))
        .map_err(db)?;
    connection
        .execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")
        .map_err(db)?;
    let tx = connection.transaction().map_err(db)?;
    let running: Vec<ash_core::TurnId> = query(
        &tx,
        "SELECT id FROM turns WHERE state_kind='running'",
        [],
        |row| id(row, "id"),
    )?;
    transactions::recover_in(&tx, &now())?;
    dispatch::reset_boot(&tx)?;
    for id in running {
        requests::finish_in(&tx, &transactions::get_turn(&tx, id)?)?;
    }
    tx.commit().map_err(db)?;
    bots::recover(&mut connection, &now())?;
    Ok(connection)
}

const LISTED_PROJECTS_SQL: &str = "SELECT p.* FROM projects p WHERE (
    NOT EXISTS(SELECT 1 FROM bot_workspaces w WHERE w.project_id=p.id)
    OR EXISTS(SELECT 1 FROM sessions s WHERE s.project_id=p.id AND s.parent_id IS NULL
        AND NOT EXISTS(SELECT 1 FROM bots b WHERE b.session_id=s.id))
)";

fn tool_owner(
    c: &Connection,
    flags: &LiveControl,
    context: &ash_core::ToolContext,
) -> Result<Session> {
    if flags.shutdown {
        return Err(AppError::StorageUnavailable.into());
    }
    if context.cancellation.is_cancelled() {
        return Err(AshError::Cancelled);
    }
    let owner = get_session(c, context.session_id)?;
    if flags.is_stopping(&owner) {
        return Err(AppError::Busy.into());
    }
    let branch = transactions::get_branch(c, owner.selected_branch_id)?;
    if branch.head
        != Some(ash_core::TurnHead::Running {
            turn_id: context.turn_id,
        })
    {
        return Err(AppError::Conflict.into());
    }
    Ok(owner)
}

impl Store {
    pub async fn open(directory: &Path) -> Result<Self> {
        let path = directory.to_owned();
        let directory = Arc::new(RwLock::new(None));
        let owner = directory.clone();
        let (sender, mut receiver) = mpsc::channel::<Job>(128);
        let (ready, result) = oneshot::channel();
        thread::Builder::new()
            .name("ash-sqlite".into())
            .spawn(move || {
                let opened = (|| {
                    let lock = ash_migrate::LockedDirectory::acquire(&path).map_err(db)?;
                    let connection = recover_database(lock.open_database().map_err(db)?)?;
                    Ok::<_, AshError>((connection, lock))
                })();
                match opened {
                    Ok((mut connection, lock)) => {
                        *owner.blocking_write() = Some(lock);
                        let closed = if ready.send(Ok(())).is_ok() {
                            loop {
                                match receiver.blocking_recv() {
                                    Some(Job::Run(work)) => work(&mut connection),
                                    Some(Job::Close(reply)) => break Some(reply),
                                    None => break None,
                                }
                            }
                        } else {
                            None
                        };
                        drop(connection);
                        // Only shutdown waits for readers, before releasing the directory to another host.
                        drop(owner.blocking_write().take());
                        if let Some(reply) = closed {
                            let _ = reply.send(());
                        }
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                }
            })
            .map_err(AshError::Io)?;
        result.await.map_err(|_| AppError::StorageUnavailable)??;
        Ok(Self {
            sender,
            input_changes: Default::default(),
            drain_waits: Default::default(),
            pending_host_waits: Default::default(),
            schedule_tokens: Default::default(),
            observers: Default::default(),
            directory,
            active_parts: Default::default(),
            executions: Default::default(),
            shutdown: Default::default(),
            control: Default::default(),
            pending_deletions: Default::default(),
            goal_drivers: Default::default(),
            #[cfg(target_os = "linux")]
            agent_terminals: Default::default(),
            reservations: Default::default(),
            model_save: Default::default(),
        })
    }
    pub(crate) async fn read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let access = self.directory.clone().read_owned().await;
        tokio::task::spawn_blocking(move || {
            let directory = access.as_ref().ok_or(AppError::StorageUnavailable)?;
            let mut connection = directory.open_read_only().map_err(db)?;
            connection
                .busy_timeout(std::time::Duration::from_secs(2))
                .map_err(db)?;
            let snapshot = connection.transaction().map_err(db)?;
            work(&snapshot)
        })
        .await
        .map_err(db)?
    }
    /// Advisory reads validate the tool invocation in the same committed
    /// snapshot as its data. They do not wait for the execution coordinator.
    async fn read_tool_snapshot<T: Send + 'static>(
        &self,
        context: ash_core::ToolContext,
        select: impl FnOnce(&Connection, Session, LiveControl) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let control = self.control.clone();
        self.read(move |db| {
            let flags = control.read().clone();
            let owner = tool_owner(db, &flags, &context)?;
            select(db, owner, flags)
        })
        .await
    }
    pub async fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, result) = oneshot::channel();
        self.sender
            .send(Job::Run(Box::new(move |connection| {
                let _ = reply.send(work(connection));
            })))
            .await
            .map_err(|_| AppError::StorageUnavailable)?;
        result.await.map_err(|_| AppError::StorageUnavailable)?
    }
    pub(crate) async fn subscribe(&self, observer: u64, scope: crate::Scope) -> Result<()> {
        let registry = self.observers.clone();
        self.call(move |c| {
            let root = match &scope {
                crate::Scope::Projects => None,
                crate::Scope::Project { project_id } => {
                    get_project(c, *project_id)?;
                    None
                }
                crate::Scope::Session { session_id } => Some(get_session(c, *session_id)?.root_id),
            };
            registry.lock().subscribe(observer, scope, root)
        })
        .await
    }
    pub async fn close(&self) -> Result<()> {
        self.shutdown.cancel();
        let (reply, result) = oneshot::channel();
        self.sender
            .send(Job::Close(reply))
            .await
            .map_err(|_| AppError::StorageUnavailable)?;
        result.await.map_err(|_| AppError::StorageUnavailable)?;
        Ok(())
    }
    pub async fn projects(&self) -> Result<Vec<Project>> {
        self.read(|c| {
            query(
                c,
                &format!("{LISTED_PROJECTS_SQL} ORDER BY p.sort_order"),
                [],
                project,
            )
        })
        .await
    }
    pub(crate) async fn listed_project(&self, id: ProjectId) -> Result<Option<Project>> {
        self.read(move |c| {
            c.query_row(
                &format!("{LISTED_PROJECTS_SQL} AND p.id=?1"),
                [id.to_string()],
                project,
            )
            .optional()
            .map_err(db)
        })
        .await
    }
    pub async fn registered_workspace(&self, directory: &Path) -> Result<Project> {
        let directory = directory.to_string_lossy().into_owned();
        self.read(move |c| {
            c.query_row(
                "SELECT p.* FROM projects p LEFT JOIN bot_workspaces w ON w.project_id=p.id
                 WHERE p.directory=?1 AND (w.project_id IS NULL OR w.bot_id IS NOT NULL OR EXISTS (
                     SELECT 1 FROM sessions s WHERE s.project_id=p.id AND s.parent_id IS NULL
                     AND NOT EXISTS (SELECT 1 FROM bots b WHERE b.session_id=s.id)
                 ))",
                [directory],
                project,
            )
            .optional()
            .map_err(db)?
            .ok_or(AppError::NotFound.into())
        })
        .await
    }
    pub async fn register_project(
        &self,
        directory: std::path::PathBuf,
        name: Option<String>,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<Project> {
        let store = self.clone();
        self.call(move |c| {
            let _permit = permit;
            let flags = store.control.read();
            if flags.shutdown { return Err(AppError::Busy.into()); }
            let tx = c.transaction().map_err(db)?;
            tx.execute("INSERT INTO projects(id,directory,name,sort_order) VALUES(?1,?2,?3,(SELECT coalesce(max(sort_order),-1)+1 FROM projects)) ON CONFLICT(directory) DO UPDATE SET archived=0,name=coalesce(excluded.name,projects.name)", params![ProjectId::new().to_string(), directory.to_string_lossy(), name]).map_err(db)?;
            let result = tx.query_row("SELECT * FROM projects WHERE directory=?1", [directory.to_string_lossy()], project).map_err(db)?;
            tx.commit().map_err(db)?;
            store.input_changes.notify_project(result.id);
            Ok(result)
        })
        .await
    }
    pub async fn session(&self, id: SessionId) -> Result<Session> {
        self.call(move |c| get_session(c, id)).await
    }
    pub async fn sessions(
        &self,
        project: Option<ProjectId>,
        root: Option<SessionId>,
    ) -> Result<Vec<Session>> {
        self.call(move |c| select_sessions(c, project, root, Ok))
            .await
    }
    pub(crate) async fn start_session(
        &self,
        request: SessionStart,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
        build: impl FnOnce(SessionId, ProjectId, &str) -> Result<Session> + Send + 'static,
    ) -> Result<(BranchId, bool)> {
        let store = self.clone();
        self.call(move |c| {
            let _permit = permit;
            let SessionStart { id, project_id, model, item_id, input } = request;
            let control = store.control.read();
            let tx = c.transaction().map_err(db)?;
            // Replay stays valid even when the original model is no longer configured.
            if let Some(branch) = start_receipt(&tx, id, project_id, &model, item_id, input.as_ref())? {
                return Ok((branch, false));
            }
            if control.shutdown {
                return Err(AppError::Busy.into());
            }
            ensure_session_id_available(&tx, id)?;
            let value = build(id, project_id, &model)?;
            let input_hash = start_input_hash(input.as_ref())?;
            let branch = value.selected_branch_id;
            create_session_in(&tx, &value, None)?;
            submit_in(&tx, branch, item_id, input, ash_core::MessageSource::User, None, ash_core::InputMode::Followup)?;
            tx.execute("INSERT INTO session_starts(session_id,project_id,model,branch_id,input_item_id,input_hash) VALUES(?1,?2,?3,?4,?5,?6)", params![id.to_string(), project_id.to_string(), model, branch.to_string(), item_id.to_string(), input_hash]).map_err(db)?;
            tx.commit().map_err(db)?;
            store.notify_input(id, false);
            Ok((branch, true))
        }).await
    }

    pub(crate) async fn create_root(
        &self,
        workspace: Option<ProjectId>,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
        build: impl FnOnce() -> Result<Session> + Send + 'static,
    ) -> Result<()> {
        let store = self.clone();
        self.call(move |c| {
            let _permit = permit;
            let control = store.control.read();
            if control.shutdown {
                return Err(AppError::Busy.into());
            }
            let tx = c.transaction().map_err(db)?;
            let value = build()?;
            if create_session_once(&tx, &value, workspace)? {
                tx.commit().map_err(db)?;
                store.input_changes.notify_session(value.id);
            }
            Ok(())
        })
        .await
    }

    #[cfg(test)]
    pub async fn create_session(&self, value: Session) -> Result<()> {
        self.create_session_with_workspace(value, None).await
    }
    #[cfg(test)]
    pub async fn create_session_with_workspace(
        &self,
        value: Session,
        workspace: Option<ProjectId>,
    ) -> Result<()> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            if create_session_once(&tx, &value, workspace)? {
                tx.commit().map_err(db)?;
            }
            Ok(())
        })
        .await
    }

    pub async fn preference(&self, key: String) -> Result<Option<String>> {
        self.call(move |c| {
            c.query_row("SELECT value FROM preferences WHERE key=?1", [key], |r| {
                r.get(0)
            })
            .optional()
            .map_err(db)
        })
        .await
    }
    pub async fn set_preference(&self, key: String, value: String) -> Result<()> {
        self.call(move |c| c.execute("INSERT INTO preferences(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key, value]).map(|_| ()).map_err(db)).await
    }
    pub(crate) async fn model_defaults(
        &self,
        catalog: crate::models::SharedCatalog,
    ) -> Result<crate::ModelDefaults> {
        self.read(move |c| {
            let catalog = catalog.read();
            let child_model = c
                .query_row(
                    "SELECT value FROM preferences WHERE key='child_model'",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .map_err(db)?;
            Ok(crate::ModelDefaults {
                model: catalog.selected.clone(),
                child_model,
            })
        })
        .await
    }
    pub(crate) async fn set_model_preference(
        &self,
        catalog: crate::models::SharedCatalog,
        model: Option<String>,
        child: bool,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<()> {
        let control = self.control.clone();
        self.call(move |c| {
            let _permit = permit;
            let guard = control.read();
            if guard.shutdown { return Err(AppError::StorageUnavailable.into()); }
            let mut current = catalog.write();
            if let Some(value) = model.as_deref() {
                current.models.context_window(value).map_err(|e| AshError::Config(e.into()))?;
            }
            let key = if child { "child_model" } else { "model" };
            if let Some(value) = model {
                c.execute("INSERT INTO preferences(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key, value]).map_err(db)?;
                if !child { current.selected = value; }
            } else {
                c.execute("DELETE FROM preferences WHERE key=?1", [key]).map_err(db)?;
            }
            Ok(())
        }).await
    }
    pub(crate) async fn publish_models(
        &self,
        catalog: crate::models::SharedCatalog,
        models: crate::Models,
    ) -> Result<()> {
        self.call(move |c| {
            let preferred: Option<String> = c
                .query_row("SELECT value FROM preferences WHERE key='model'", [], |r| {
                    r.get(0)
                })
                .optional()
                .map_err(db)?;
            let selected = models
                .select(None, preferred.as_deref())
                .map_err(|e| AshError::Config(e.into()))?;
            *catalog.write() = crate::models::Catalog {
                models: Arc::new(models),
                selected,
            };
            Ok(())
        })
        .await
    }
    pub(crate) async fn rename_session(
        &self,
        id: SessionId,
        title: String,
        expected: u64,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<()> {
        if title.trim().is_empty() {
            return Err(AshError::Config("session title must not be empty".into()));
        }
        let control = self.control.clone();
        let changes = self.input_changes.clone();
        self.call(move |c| {
            let _permit = permit;
            let flags = control.read();
            if flags.branches.contains(&id) || flags.shutdown {
                return Err(AppError::Busy.into());
            }
            let tx = c.transaction().map_err(db)?;
            get_session(&tx, id)?;
            let changed = tx
                .execute(
                    "UPDATE sessions SET title=?2,revision=revision+1 WHERE id=?1 AND revision=?3",
                    params![id.to_string(), title.trim(), integer(expected)?],
                )
                .map_err(db)?;
            if changed == 0 {
                return Err(AppError::Conflict.into());
            }
            tx.commit().map_err(db)?;
            changes.notify_session(id);
            Ok(())
        })
        .await
    }
    #[cfg(test)]
    pub async fn update_session(&self, value: Session, expected: u64) -> Result<()> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            update_session_in(&tx, &value, expected)?;
            tx.commit().map_err(db)
        })
        .await
    }
    pub(crate) async fn resolve_session_model(
        &self,
        id: SessionId,
        is_bot: bool,
        expected: Option<u64>,
        catalog: crate::models::SharedCatalog,
    ) -> Result<(Session, Arc<crate::Models>)> {
        let control = self.control.clone();
        self.call(move |c| {
            let flags = control.read();
            let tx = c.transaction().map_err(db)?;
            let session = get_session(&tx, id)?;
            if flags.is_stopping(&session) {
                return Err(AppError::Busy.into());
            }
            if expected.is_some_and(|revision| revision != session.revision) {
                return Err(AppError::Conflict.into());
            }
            let resolved = resolve_session_model_in(&tx, session, is_bot, &catalog)?;
            tx.commit().map_err(db)?;
            Ok(resolved)
        })
        .await
    }
    #[cfg(target_os = "linux")]
    pub(crate) async fn reserve_agent_terminal(
        &self,
        context: ash_core::ToolContext,
        log_root: std::path::PathBuf,
        launch_shell: Arc<Path>,
    ) -> std::result::Result<crate::agent_terminal::Registration, ash_core::ToolError> {
        let store = self.clone();
        self.call(move |db| {
            // Run on the writer so archive cannot commit between admission and registration.
            // The existing live-control lock orders registration against Stop and shutdown.
            let flags = store.control.read();
            let owner = tool_owner(db, &flags, &context)?;
            if owner.archived
                || (owner.root_id != owner.id && get_session(db, owner.root_id)?.archived)
            {
                return Err(AppError::Forbidden.into());
            }
            Ok(store
                .agent_terminals
                .reserve(owner.id, owner.root_id, &log_root, launch_shell))
        })
        .await
        .map_err(|error| match error {
            AshError::Cancelled => ash_core::ToolError::Cancelled,
            other => ash_core::ToolError::Execution(other.to_string()),
        })?
    }
    pub async fn set_session_archived(
        &self,
        id: SessionId,
        archived: bool,
        expected: u64,
    ) -> Result<()> {
        let store = self.clone();
        self.call(move |c| {
            let flags = store.control.read();
            if flags.shutdown || flags.branches.contains(&id) {
                return Err(AppError::Busy.into());
            }
            let tx = c.transaction().map_err(db)?;
            let session = get_session(&tx, id)?;
            set_session_archived_in(&tx, id, archived, expected)?;
            tx.commit().map_err(db)?;
            if archived {
                #[cfg(target_os = "linux")]
                store.agent_terminals.cancel_scope(id);
                store
                    .goal_drivers
                    .lock()
                    .disarm(session.root_id, crate::GoalDisarmReason::Inactive);
            }
            store.input_changes.notify_session(id);
            if let Some(parent) = session.parent_id {
                store.input_changes.notify_session(parent);
            }
            store
                .observers
                .lock()
                .publish(crate::Change::ArchivesChanged, None);
            Ok(())
        })
        .await
    }
    pub async fn archive_sessions(
        &self,
        project_id: ProjectId,
        targets: Vec<SessionArchiveTarget>,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<()> {
        if targets.is_empty() {
            return Err(AshError::Config("archive batch must not be empty".into()));
        }
        let mut roots = HashSet::with_capacity(targets.len());
        if targets
            .iter()
            .any(|target| !roots.insert(target.session_id))
        {
            return Err(AshError::Config(
                "duplicate session in archive batch".into(),
            ));
        }
        let store = self.clone();
        self.call(move |c| {
            let _permit = permit;
            let flags = store.control.read();
            if flags.shutdown || !flags.branches.is_disjoint(&roots) {
                return Err(AppError::Busy.into());
            }
            let tx = c.transaction().map_err(db)?;
            get_project(&tx, project_id)?;
            for target in targets {
                let session = get_session(&tx, target.session_id)?;
                if session.project_id != project_id || session.parent_id.is_some() {
                    return Err(AppError::Forbidden.into());
                }
                if session.archived || session.revision != target.expected_revision {
                    return Err(AppError::Conflict.into());
                }
                set_session_archived_in(&tx, session.id, true, target.expected_revision)?;
            }
            tx.commit().map_err(db)?;
            #[cfg(target_os = "linux")]
            store.agent_terminals.cancel_roots(&roots);
            {
                let mut goals = store.goal_drivers.lock();
                for root in &roots {
                    goals.disarm(*root, crate::GoalDisarmReason::Inactive);
                }
            }
            store.input_changes.notify_archived(project_id, roots);
            store
                .observers
                .lock()
                .publish(crate::Change::ArchivesChanged, None);
            Ok(())
        })
        .await
    }
    /// An explicit session model choice also pins a Bot override, in the same revision transaction.
    pub(crate) async fn set_session_model(
        &self,
        id: SessionId,
        model: String,
        expected: u64,
        catalog: crate::models::SharedCatalog,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<()> {
        let store = self.clone();
        self.call(move |c| {
            let _permit = permit;
            let flags = store.control.read();
            let tx = c.transaction().map_err(db)?;
            let mut value = get_session(&tx, id)?;
            let running: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM turns WHERE session_id=?1 AND state_kind='running')", [id.to_string()], |row| row.get(0)).map_err(db)?;
            if running || flags.is_stopping(&value) { return Err(AppError::Busy.into()); }
            catalog.read().models.context_window(&model).map_err(|e| AshError::Config(e.into()))?;
            value.config.model = ash_core::ModelId::new(model);
            update_session_in(&tx, &value, expected)?;
            tx.execute(
                "UPDATE bots SET model_override=?2 WHERE session_id=?1",
                params![id.to_string(), value.config.model.as_str()],
            ).map_err(db)?;
            tx.commit().map_err(db)?;
            store.input_changes.notify_session(id);
            Ok(())
        }).await
    }
    pub(crate) async fn request_delete(
        &self,
        id: SessionId,
        expected: u64,
        require_bot: bool,
    ) -> Result<()> {
        let store = self.clone();
        let (reply, result) = oneshot::channel();
        self.call(move |c| {
            let mut flags = store.control.write();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            let tx = c.transaction().map_err(db)?;
            let owner = get_session(&tx, id)?;
            if require_bot && bots::bot_enabled(&tx, id)?.is_none() {
                return Err(AppError::NotFound.into());
            }
            ensure_no_bot_threads(&tx, id)?;
            if owner.revision != expected {
                return Err(AppError::Conflict.into());
            }
            let mut deletes = store.pending_deletions.lock();
            if flags.is_stopping(&owner)
                || deletes
                    .values()
                    .any(|pending| pending.root == owner.root_id)
            {
                return Err(AppError::Busy.into());
            }
            dispatch::pause_scope(&tx, &owner)?;
            tx.commit().map_err(db)?;
            store
                .goal_drivers
                .lock()
                .disarm(owner.root_id, crate::GoalDisarmReason::Stop);
            deletes.insert(
                id,
                PendingDeletion {
                    root: owner.root_id,
                    reply,
                },
            );
            flags.scopes.insert(id);
            flags.pending_stops.insert(id);
            store.input_changes.ready.notify_one();
            Ok(())
        })
        .await?;
        tokio::select! {
            biased;
            result = result => result.map_err(|_| AppError::OutcomeUnknown)?,
            _ = self.shutdown.cancelled() => Err(AppError::StorageUnavailable.into()),
        }
    }
    pub async fn delete_session(&self, id: SessionId) -> Result<Vec<Session>> {
        let store = self.clone();
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            tx.execute_batch("PRAGMA defer_foreign_keys=ON;")
                .map_err(db)?;
            let target = get_session(&tx, id)?;
            ensure_no_bot_threads(&tx, id)?;
            let deleted = query(
                &tx,
                "SELECT * FROM sessions WHERE id=?1 OR root_id=?1",
                [id.to_string()],
                session,
            )?;
            tx.execute("DELETE FROM agent_creations WHERE session_id IN (SELECT id FROM sessions WHERE id=?1 OR root_id=?1) OR source_session IN (SELECT id FROM sessions WHERE id=?1 OR root_id=?1)",[id.to_string()]).map_err(db)?;
            tx.execute("DELETE FROM host_operations WHERE owner_session IN (SELECT id FROM sessions WHERE id=?1 OR root_id=?1)",[id.to_string()]).map_err(db)?;
            tx.execute("DELETE FROM goals WHERE session_id IN (SELECT id FROM sessions WHERE id=?1 OR root_id=?1)",[id.to_string()]).map_err(db)?;
            tx.execute(
                "DELETE FROM sessions WHERE id=?1 OR root_id=?1",
                [id.to_string()],
            )
            .map_err(db)?;
            tx.commit().map_err(db)?;
            store.observers.lock().deleted(&deleted);
            if let Some(parent) = target.parent_id {
                store.input_changes.notify_session(parent);
            }
            if deleted.iter().any(|session| session.archived) {
                store.observers.lock().publish(crate::Change::ArchivesChanged, None);
            }
            Ok(deleted)
        })
        .await
    }
    pub async fn reorder_project(
        &self,
        id: ProjectId,
        before_project_id: Option<ProjectId>,
    ) -> Result<()> {
        let changes = self.input_changes.clone();
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let source = get_project(&tx, id)?;
            if source.archived {
                return Err(AppError::Conflict.into());
            }
            if let Some(anchor) = before_project_id {
                if get_project(&tx, anchor)?.archived {
                    return Err(AppError::Conflict.into());
                }
                if anchor == id {
                    return Ok(());
                }
            }
            let mut projects: Vec<ProjectId> = query(
                &tx,
                "SELECT id FROM projects WHERE id!=?1 ORDER BY sort_order",
                [id.to_string()],
                |row| self::id(row, "id"),
            )?;
            let position = match before_project_id {
                Some(anchor) => projects
                    .iter()
                    .position(|project| *project == anchor)
                    .ok_or(AppError::NotFound)?,
                None => projects.len(),
            };
            projects.insert(position, id);
            for (position, project) in projects.iter().enumerate() {
                tx.execute(
                    "UPDATE projects SET sort_order=?2 WHERE id=?1",
                    params![project.to_string(), position as i64],
                )
                .map_err(db)?;
            }
            tx.commit().map_err(db)?;
            changes.notify_projects();
            Ok(())
        })
        .await
    }
    pub async fn update_project(
        &self,
        id: ProjectId,
        name: Option<String>,
        archived: bool,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<Project> {
        let store = self.clone();
        self.call(move |c| {
            let _permit = permit;
            let flags = store.control.read();
            if flags.shutdown { return Err(AppError::Busy.into()); }
            let tx = c.transaction().map_err(db)?;
            let changed = tx.execute(
                "UPDATE projects SET name=?2,archived=?3 WHERE id=?1",
                params![id.to_string(), name, archived],
            ).map_err(db)?;
            if changed == 0 { return Err(AppError::NotFound.into()); }
            let project = get_project(&tx, id)?;
            let mut disarmed = Vec::new();
            if archived {
                tx.execute("UPDATE sessions SET dispatch_state='idle' WHERE project_id=?1 AND dispatch_state IN ('queued','resume')", [id.to_string()]).map_err(db)?;
                let roots = store.goal_drivers.lock().armed_roots();
                for root in roots {
                    let belongs: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM sessions s JOIN session_workspaces w ON w.session_id=s.id WHERE s.id=?1 AND (s.project_id=?2 OR w.project_id=?2))",
                        params![root.to_string(), id.to_string()], |row| row.get(0),
                    ).map_err(db)?;
                    if belongs { disarmed.push(root); }
                }
            }
            tx.commit().map_err(db)?;
            if !disarmed.is_empty() {
                let mut goals = store.goal_drivers.lock();
                for root in disarmed { goals.disarm(root, crate::GoalDisarmReason::Inactive); }
            }
            store.input_changes.notify_project(id);
            Ok(project)
        }).await
    }
}
fn get_project(c: &Connection, id: ProjectId) -> Result<Project> {
    c.query_row(
        "SELECT * FROM projects WHERE id=?1",
        [id.to_string()],
        project,
    )
    .optional()
    .map_err(db)?
    .ok_or(AppError::NotFound.into())
}
fn ensure_no_bot_threads(c: &Connection, id: SessionId) -> Result<()> {
    let has_threads: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_threads WHERE owner_id=?1)",
            [id.to_string()],
            |row| row.get(0),
        )
        .map_err(db)?;
    if has_threads {
        return Err(AshError::Config(
            "请先删除已接入的外部会话，再删除 Bot".into(),
        ));
    }
    Ok(())
}
fn get_session(c: &Connection, id: SessionId) -> Result<Session> {
    c.query_row(
        "SELECT * FROM sessions WHERE id=?1",
        [id.to_string()],
        session,
    )
    .optional()
    .map_err(db)?
    .ok_or(AppError::NotFound.into())
}
fn select_sessions<T>(
    c: &Connection,
    project: Option<ProjectId>,
    root: Option<SessionId>,
    mut read: impl FnMut(Session) -> Result<T>,
) -> Result<Vec<T>> {
    let sql = match (project, root) {
        (Some(_), Some(_)) => {
            "SELECT * FROM sessions WHERE project_id=?1 AND root_id=?2 ORDER BY id"
        }
        (Some(_), None) => "SELECT * FROM sessions WHERE project_id=?1 ORDER BY id",
        (None, Some(_)) => "SELECT * FROM sessions WHERE root_id=?1 ORDER BY id",
        (None, None) => "SELECT * FROM sessions ORDER BY id",
    };
    let filter = project
        .map(|id| id.to_string())
        .into_iter()
        .chain(root.map(|id| id.to_string()));
    let mut statement = c.prepare(sql).map_err(db)?;
    let rows = statement
        .query_map(rusqlite::params_from_iter(filter), session)
        .map_err(db)?;
    rows.map(|row| read(row.map_err(db)?)).collect()
}
fn query<T, P: rusqlite::Params>(
    c: &Connection,
    sql: &str,
    params: P,
    read: fn(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut statement = c.prepare(sql).map_err(db)?;
    let rows = statement.query_map(params, read).map_err(db)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db)
}

// Branch IDs already belong to one session; the session predicate lets SQLite seek
// directly to the selected branch's pending turns in turns_branch_state.
const QUEUED_COUNT_SQL: &str = "SELECT count(*) FROM turns
    WHERE session_id=?1
      AND branch_id=(SELECT selected_branch_id FROM sessions WHERE id=?1)
      AND state_kind='pending'";

fn item_exists(c: &Connection, id: ash_core::ItemId) -> Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM items WHERE id=?1)",
        [id.to_string()],
        |r| r.get(0),
    )
    .map_err(db)
}

fn startable_input_in(c: &Connection, branch: BranchId) -> Result<bool> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM turns t JOIN items i ON i.id=t.first_item_id
         WHERE t.branch_id=:branch AND t.state_kind='pending'
         AND {})",
        transactions::eligible_input("0")
    );
    c.query_row(
        &sql,
        rusqlite::named_params! {":branch": branch.to_string()},
        |row| row.get(0),
    )
    .map_err(db)
}

fn check_inbox_head(
    c: &Connection,
    flags: &LiveControl,
    session: SessionId,
    branch: BranchId,
    turn: ash_core::TurnId,
    cancellation: &ash_core::CancellationToken,
) -> Result<()> {
    let owner = get_session(c, session)?;
    if cancellation.is_cancelled()
        || flags.is_stopping(&owner)
        || owner.selected_branch_id != branch
        || transactions::get_branch(c, branch)?.head
            != Some(ash_core::TurnHead::Running { turn_id: turn })
    {
        return Err(AppError::Conflict.into());
    }
    Ok(())
}

impl Store {
    pub(crate) fn execution_cancellation(
        &self,
        turn: ash_core::TurnId,
    ) -> ash_core::CancellationToken {
        self.execution_signals(turn).cancel
    }

    fn execution_signals(&self, turn: ash_core::TurnId) -> ExecutionSignals {
        self.executions.lock().entry(turn).or_default().clone()
    }

    pub(crate) fn retire_execution(&self, turn: ash_core::TurnId) {
        if let Some(signals) = self.executions.lock().remove(&turn) {
            signals.retired.cancel();
        }
    }

    fn cancel_running(&self, c: &Connection, turn: &ash_core::Turn) -> Result<()> {
        let root = get_session(c, turn.session_id)?.root_id;
        self.goal_drivers
            .lock()
            .disarm(root, crate::GoalDisarmReason::Stop);
        // A durable claim can be visible just before Runtime spawns its task.
        // Both paths use this same per-Turn token; no replacement Turn is affected.
        self.execution_cancellation(turn.id).cancel();
        Ok(())
    }

    pub(crate) async fn cancel_execution(
        &self,
        session: SessionId,
        id: ash_core::TurnId,
    ) -> Result<()> {
        let store = self.clone();
        self.call(move |c| {
            let turn = transactions::get_turn(c, id)?;
            if turn.session_id != session {
                return Err(AppError::NotFound.into());
            }
            match turn.state {
                ash_core::TurnState::Running { .. } => store.cancel_running(c, &turn),
                ash_core::TurnState::Finished { .. } => Ok(()),
                ash_core::TurnState::Pending { .. } | ash_core::TurnState::Withdrawn { .. } => {
                    Err(AppError::Conflict.into())
                }
            }
        })
        .await
    }

    pub(crate) async fn cancel_input_execution(
        &self,
        session: SessionId,
        id: ash_core::ItemId,
    ) -> Result<()> {
        let store = self.clone();
        self.call(move |c| {
            let item = transactions::get_item(c, id)?;
            if item.session_id != session {
                return Err(AppError::NotFound.into());
            }
            if !matches!(
                item.body,
                ash_core::ItemBody::Message {
                    source: ash_core::MessageSource::User,
                    submission: Some(_),
                    ..
                }
            ) {
                return Err(AppError::Conflict.into());
            }
            let turn = transactions::get_turn(c, item.turn_id)?;
            if matches!(turn.state, ash_core::TurnState::Running { .. }) {
                store.cancel_running(c, &turn)?;
            }
            Ok(())
        })
        .await
    }

    #[cfg(test)]
    pub async fn item(&self, id: ash_core::ItemId) -> Result<Arc<ash_core::Item>> {
        self.call(move |c| transactions::get_item(c, id).map(Arc::new))
            .await
    }
    pub(crate) async fn read_item(&self, id: ash_core::ItemId) -> Result<Arc<ash_core::Item>> {
        self.read(move |c| transactions::get_item(c, id).map(Arc::new))
            .await
    }
    #[cfg(test)]
    pub async fn turn(&self, id: ash_core::TurnId) -> Result<ash_core::Turn> {
        self.call(move |c| transactions::get_turn(c, id)).await
    }
    pub(crate) async fn read_turn(&self, id: ash_core::TurnId) -> Result<ash_core::Turn> {
        self.read(move |c| transactions::get_turn(c, id)).await
    }
    #[cfg(test)]
    pub async fn items(&self, id: ash_core::TurnId) -> Result<Vec<ash_core::Item>> {
        self.call(move |c| transactions::items(c, id)).await
    }
    #[cfg(test)]
    pub async fn item_exists(&self, id: ash_core::ItemId) -> Result<bool> {
        self.call(move |c| item_exists(c, id)).await
    }
    #[cfg(test)]
    pub async fn branch(&self, id: BranchId) -> Result<ash_core::TurnBranch> {
        self.call(move |c| transactions::get_branch(c, id)).await
    }
    #[cfg(test)]
    pub async fn branches(&self, session: SessionId) -> Result<Vec<ash_core::TurnBranch>> {
        self.call(move |c| branch_records(c, session)).await
    }
    pub async fn context(
        &self,
        id: BranchId,
        current: Option<ash_core::TurnId>,
    ) -> Result<Vec<(ash_core::Turn, Vec<ash_core::Item>)>> {
        self.call(move |c| transactions::history(c, &transactions::get_branch(c, id)?, current))
            .await
    }
    #[cfg(test)]
    pub async fn startable_input_pending(&self, branch: BranchId) -> Result<bool> {
        self.read(move |c| startable_input_in(c, branch)).await
    }
    pub(crate) async fn read_wait_targets(
        &self,
        root: SessionId,
        owner: SessionId,
        ids: Option<Vec<SessionId>>,
        active: HashSet<SessionId>,
    ) -> Result<Vec<SessionId>> {
        self.read(move |c| {
            if let Some(ids) = ids {
                for id in &ids {
                    match get_session(c, *id) {
                        Ok(child) if child.parent_id == Some(owner) => {}
                        Err(AshError::App(AppError::NotFound)) => {}
                        Ok(_) => return Err(AppError::Forbidden.into()),
                        Err(error) => return Err(error),
                    }
                }
                return Ok(ids);
            }
            let children = query(
                c,
                "SELECT * FROM sessions WHERE root_id=?1 AND parent_id=?2 ORDER BY id",
                params![root.to_string(), owner.to_string()],
                session,
            )?;
            let mut ids = Vec::new();
            for child in children {
                if active.contains(&child.id) || startable_input_in(c, child.selected_branch_id)? {
                    ids.push(child.id);
                }
            }
            Ok(ids)
        })
        .await
    }
    pub(crate) async fn read_wait_states(
        &self,
        ids: Vec<SessionId>,
        active: HashSet<SessionId>,
    ) -> Result<Vec<crate::TargetState>> {
        use crate::{AgentState, TargetState};
        self.read(move |c| {
            ids.into_iter()
                .map(|agent_id| {
                    let state = match get_session(c, agent_id) {
                        Err(AshError::App(AppError::NotFound)) => AgentState::Deleted,
                        Err(error) => return Err(error),
                        Ok(_) if active.contains(&agent_id) => AgentState::Running,
                        Ok(target) => {
                            let dispatch = dispatch::state(c, agent_id)?;
                            if startable_input_in(c, target.selected_branch_id)? {
                                if dispatch.is_enabled() {
                                    AgentState::Queued
                                } else {
                                    AgentState::Paused
                                }
                            } else if dispatch.is_paused() {
                                AgentState::Paused
                            } else {
                                AgentState::Idle
                            }
                        }
                    };
                    Ok(TargetState { agent_id, state })
                })
                .collect()
        })
        .await
    }
    pub async fn input_available(
        &self,
        branch: BranchId,
        turn: ash_core::TurnId,
        promoted: std::collections::HashSet<ash_core::ItemId>,
        reserved: std::collections::HashSet<ash_core::ItemId>,
    ) -> Result<bool> {
        self.call(move|c| {
            let current=transactions::get_branch(c,branch)?;
            if current.head!=Some(ash_core::TurnHead::Running {turn_id:turn}) {return Ok(false);}
            c.query_row("SELECT EXISTS(SELECT 1 FROM turns t JOIN items i ON i.id=t.first_item_id WHERE t.branch_id=?1 AND t.state_kind='pending' AND i.id NOT IN (SELECT value FROM json_each(?3)) AND (json_extract(i.body,'$.submission.original_mode') IN ('steer','inject') OR (json_extract(i.body,'$.submission.original_mode')='followup' AND json_extract(i.body,'$.source.kind')='user' AND i.id IN (SELECT value FROM json_each(?2)))))",params![branch.to_string(),encode(&promoted)?,encode(&reserved)?],|row|row.get(0)).map_err(db)
        }).await
    }
    #[cfg(test)]
    pub async fn inbox(&self, branch: BranchId) -> Result<Vec<Arc<ash_core::Item>>> {
        self.call(move |c| {
            transactions::pending(c, branch)?
                .into_iter()
                .map(|turn| match turn.state {
                    ash_core::TurnState::Pending { first_item } => {
                        transactions::get_item(c, first_item).map(Arc::new)
                    }
                    _ => Err(AppError::Conflict.into()),
                })
                .collect()
        })
        .await
    }
    pub(crate) async fn validate_promotion(
        &self,
        session: SessionId,
        branch: BranchId,
        turn: ash_core::TurnId,
        item_id: ash_core::ItemId,
        cancellation: ash_core::CancellationToken,
    ) -> Result<()> {
        let control = self.control.clone();
        self.call(move |c| {
            let flags = control.read();
            check_inbox_head(c, &flags, session, branch, turn, &cancellation)?;
            let item = transactions::get_item(c, item_id)?;
            let owner = transactions::get_turn(c, item.turn_id)?;
            if owner.branch_id != branch
                || owner.state
                    != (ash_core::TurnState::Pending {
                        first_item: item_id,
                    })
                || !matches!(
                    item.body,
                    ash_core::ItemBody::Message {
                        source: ash_core::MessageSource::User,
                        submission: Some(ash_core::Submission {
                            original_mode: ash_core::InputMode::Followup,
                            ..
                        }),
                        ..
                    }
                )
            {
                return Err(AppError::Conflict.into());
            }
            Ok(())
        })
        .await
    }
    pub(crate) async fn reserve_inbox(
        &self,
        session: SessionId,
        branch: BranchId,
        turn: ash_core::TurnId,
        promoted: std::collections::HashSet<ash_core::ItemId>,
        reservations: crate::runtime::SharedReservations,
        cancellation: ash_core::CancellationToken,
    ) -> Result<(ash_core::PartId, Vec<Arc<ash_core::Item>>)> {
        let shared = self.reservations.clone();
        let control = self.control.clone();
        self.call(move |c| {
            let flags = control.read();
            check_inbox_head(c, &flags, session, branch, turn, &cancellation)?;
            let mut items = Vec::new();
            for pending in transactions::pending(c, branch)? {
                let ash_core::TurnState::Pending { first_item } = pending.state else {
                    return Err(AppError::Conflict.into());
                };
                let item = Arc::new(transactions::get_item(c, first_item)?);
                let ash_core::ItemBody::Message {
                    submission: Some(submission),
                    ..
                } = &item.body
                else {
                    return Err(AppError::Conflict.into());
                };
                if submission.original_mode != ash_core::InputMode::Followup
                    || promoted.contains(&item.id)
                {
                    items.push(item);
                }
            }
            let part = ash_core::PartId::new();
            let mut map = reservations.lock();
            if !map.is_empty() {
                return Err(AppError::Conflict.into());
            }
            for item in &items {
                map.insert(
                    item.id,
                    crate::runtime::Reservation {
                        part_id: part,
                        input: item.clone(),
                    },
                );
            }
            drop(map);
            shared.lock().insert(session, reservations);
            Ok((part, items))
        })
        .await
    }
    pub(crate) async fn submit_user_input(
        &self,
        branch: BranchId,
        item_id: ash_core::ItemId,
        input: ValidatedInput,
        reply_to: Option<ash_core::ItemId>,
        mode: ash_core::InputMode,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<()> {
        use ash_core::{InputMode, ItemRef, MessageSource, Reference};
        let store = self.clone();
        self.call(move |c| {
            let _permit = permit;
            let control = store.control.read();
            let tx = c.transaction().map_err(db)?;
            let session = get_session(&tx, transactions::get_branch(&tx, branch)?.session_id)?;
            if bots::bot_thread_owner(&tx, session.root_id)?.is_some() {
                return Err(AppError::Forbidden.into());
            }
            let existing = item_exists(&tx, item_id)?;
            if !existing {
                if control.is_stopping(&session) {
                    return Err(AppError::Busy.into());
                }
                if mode != InputMode::Inject
                    && !bots::workspace_allowed(&tx, session.root_id, workspaces::project_in(&tx, session.id)?)?
                {
                    return Err(AppError::Forbidden.into());
                }
            }
            let reply_to = reply_to.map(|id| {
                let item = transactions::get_item(&tx, id)?;
                Ok::<_, AshError>(Reference::Item { target: ItemRef {
                    session_id: item.session_id, item_id: item.id, content_index: None,
                } })
            }).transpose()?;
            let (item, fresh) = submit_in(&tx, branch, item_id, input, MessageSource::User, reply_to, mode)?;
            // Revocation follows a successful commit on the same worker as automatic claim.
            // An exact replay never revokes a subsequently re-armed grant.
            tx.commit().map_err(db)?;
            drop(control);
            if fresh {
                store.goal_drivers.lock().disarm(session.root_id, crate::GoalDisarmReason::Input);
                tracing::debug!(target: "ash_app::execution", phase = "queued", session_id = %session.id, branch_id = %branch, turn_id = %item.turn_id, %item_id);
                store.notify_input(session.id, false);
            }
            Ok(())
        }).await
    }
    #[cfg(test)]
    pub async fn send_mode(
        &self,
        branch: BranchId,
        id: ash_core::ItemId,
        input: Input,
        source: Option<ash_core::Reference>,
        reply_to: Option<ash_core::Reference>,
        mode: ash_core::InputMode,
    ) -> Result<(Arc<ash_core::Item>, bool)> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let value = submit_in(
                &tx,
                branch,
                id,
                ValidatedInput::new(input)?,
                source.map_or(ash_core::MessageSource::User, |source| {
                    ash_core::MessageSource::Agent { source }
                }),
                reply_to,
                mode,
            )?;
            tx.commit().map_err(db)?;
            Ok((Arc::new(value.0), value.1))
        })
        .await
    }
    #[cfg(test)]
    pub async fn claim_authorized(
        &self,
        branch: BranchId,
        permission: StartPermission,
    ) -> Result<Option<(Arc<ash_core::Item>, ash_core::Turn)>> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let turn = transactions::admit_in(
                &tx,
                branch,
                match permission {
                    StartPermission::Queued => transactions::Admission::Queued,
                    StartPermission::Resume => transactions::Admission::Resume,
                },
                &now(),
            )?;
            let result = turn
                .map(|turn| {
                    let first = transactions::items(&tx, turn.id)?
                        .into_iter()
                        .next()
                        .ok_or(AppError::Conflict)?;
                    Ok::<_, AshError>((Arc::new(first), turn))
                })
                .transpose()?;
            tx.commit().map_err(db)?;
            Ok(result)
        })
        .await
    }
    pub async fn confirm(
        &self,
        turn: ash_core::TurnId,
        batch: transactions::Confirmation,
        promoted: std::collections::HashSet<ash_core::ItemId>,
    ) -> Result<(ash_core::Turn, Vec<ash_core::Item>)> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let turn = transactions::confirm_in(&tx, turn, &batch, &promoted)?;
            let items = transactions::items(&tx, turn.id)?;
            tx.commit().map_err(db)?;
            Ok((turn, items))
        })
        .await
    }
    pub async fn finish_execution(
        &self,
        id: ash_core::TurnId,
        result: ash_core::TurnResult,
        usage: Usage,
    ) -> Result<(ash_core::Turn, Option<Arc<ash_core::Item>>)> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let at = now();
            let queue_reply = matches!(
                result,
                ash_core::TurnResult::Stopped(ash_core::StopReason::EndTurn)
            ) && tx
                .query_row(
                    "SELECT state_kind='running' FROM turns WHERE id=?1",
                    [id.to_string()],
                    |row| row.get::<_, bool>(0),
                )
                .optional()
                .map_err(db)?
                .unwrap_or(false);
            let running = tx
                .query_row(
                    "SELECT state_kind='running' FROM turns WHERE id=?1",
                    [id.to_string()],
                    |row| row.get::<_, bool>(0),
                )
                .optional()
                .map_err(db)?
                .unwrap_or(false);
            let pause = matches!(
                result,
                ash_core::TurnResult::Failed(_) | ash_core::TurnResult::Interrupted
            );
            let turn = transactions::finish_in(&tx, id, result, usage, &at)?;
            if running && pause && bots::bot_enabled(&tx, turn.session_id)?.is_none() {
                dispatch::set(&tx, turn.session_id, DispatchState::Paused)?;
            }
            if queue_reply {
                bots::enqueue_finished_reply(&tx, &turn, &at)?;
            }
            let report = requests::finish_in(&tx, &turn)?.map(Arc::new);
            tx.commit().map_err(db)?;
            Ok((turn, report))
        })
        .await
    }
    pub async fn withdraw(
        &self,
        session: SessionId,
        id: ash_core::ItemId,
    ) -> Result<Arc<ash_core::Item>> {
        let control = self.control.clone();
        let reservations = self.reservations.clone();
        let store = self.clone();
        self.call(move |c| {
            let guard = control.read();
            if guard.branches.contains(&session) {
                return Err(AppError::Busy.into());
            }
            if reservations
                .lock()
                .get(&session)
                .is_some_and(|items| items.lock().contains_key(&id))
            {
                return Err(AppError::Busy.into());
            }
            let owner: Option<SessionId> = c
                .query_row(
                    "SELECT session_id FROM items WHERE id=?1",
                    [id.to_string()],
                    |row| crate::storage::id(row, "session_id"),
                )
                .optional()
                .map_err(db)?;
            if owner != Some(session) {
                return Err(AppError::NotFound.into());
            }
            let item = transactions::withdraw(c, id, &now())?;
            store.notify_input(session, false);
            Ok(Arc::new(item))
        })
        .await
    }
    #[cfg(test)]
    pub async fn queued_count(&self, session: SessionId) -> Result<usize> {
        self.call(move |c| queued_count(c, session)).await
    }
    #[cfg(test)]
    pub async fn last_result(&self, session: SessionId) -> Result<Option<ash_core::TurnResult>> {
        self.call(move |c| {
            let session = get_session(c, session)?;
            let branch = transactions::get_branch(c, session.selected_branch_id)?;
            last_result(c, &branch)
        })
        .await
    }
    #[cfg(test)]
    pub async fn usage(&self, session: SessionId) -> Result<Usage> {
        self.call(move |c| session_usage(c, session)).await
    }
}

fn queued_count(c: &Connection, session: SessionId) -> Result<usize> {
    c.query_row(QUEUED_COUNT_SQL, [session.to_string()], |row| {
        row.get::<_, u32>(0)
    })
    .map(|n| n as usize)
    .map_err(db)
}

fn last_result(
    c: &Connection,
    branch: &ash_core::TurnBranch,
) -> Result<Option<ash_core::TurnResult>> {
    let Some(cursor) = branch_order::endpoint(branch.head.as_ref()) else {
        return Ok(None);
    };
    let turn_id = match cursor {
        ash_core::TurnCursor::EndOfTurn { turn_id }
        | ash_core::TurnCursor::ThroughItem { turn_id, .. } => turn_id,
    };
    Ok(match transactions::get_turn(c, turn_id)?.state {
        ash_core::TurnState::Finished { result, .. } => Some(result),
        _ => None,
    })
}

fn session_usage(c: &Connection, session: SessionId) -> Result<Usage> {
    c.query_row(
        "SELECT coalesce(sum(json_extract(state,'$.usage.input_tokens')),0) input_tokens,
                coalesce(sum(json_extract(state,'$.usage.output_tokens')),0) output_tokens,
                coalesce(sum(json_extract(state,'$.usage.generation_ms')),0) generation_ms
         FROM turns WHERE session_id=?1",
        [session.to_string()],
        |row| {
            Ok(Usage {
                input_tokens: natural(row, "input_tokens")?,
                output_tokens: natural(row, "output_tokens")?,
                generation_ms: natural(row, "generation_ms")?,
            })
        },
    )
    .map_err(db)
}

pub(crate) fn branch_records(
    c: &Connection,
    session: SessionId,
) -> Result<Vec<ash_core::TurnBranch>> {
    query(
        c,
        "SELECT id FROM branches WHERE session_id=?1 ORDER BY id",
        [session.to_string()],
        |row| id(row, "id"),
    )?
    .into_iter()
    .map(|id| transactions::get_branch(c, id))
    .collect()
}

pub(super) fn submit_in(
    tx: &rusqlite::Transaction<'_>,
    branch: BranchId,
    id: ash_core::ItemId,
    input: ValidatedInput,
    source: ash_core::MessageSource,
    reply_to: Option<ash_core::Reference>,
    mode: ash_core::InputMode,
) -> Result<(ash_core::Item, bool)> {
    let title = input
        .as_ref()
        .title()
        .map(|text| text.chars().take(100).collect::<String>());
    let (item, fresh) = transactions::submit_checked_in(
        tx,
        &transactions::SubmissionRequest {
            branch_id: branch,
            item_id: id,
            turn_id: uuid::Uuid::new_v5(
                &uuid::Uuid::NAMESPACE_OID,
                format!("ash.turn/{id}").as_bytes(),
            )
            .into(),
            input: input.0,
            source,
            mode,
            reply_to,
            created_at: now(),
        },
    )?;
    if fresh {
        tx.execute(
            "UPDATE sessions SET title=coalesce(title,?2) WHERE id=?1",
            params![item.session_id.to_string(), title],
        )
        .map_err(db)?;
    }
    Ok((item, fresh))
}

fn start_input_hash(input: &Input) -> Result<String> {
    use sha2::{Digest, Sha256};
    struct HashWriter(Sha256);
    impl std::io::Write for HashWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = HashWriter(Sha256::new());
    serde_json::to_writer(&mut writer, input).map_err(db)?;
    Ok(format!("{:x}", writer.0.finalize()))
}

fn start_receipt(
    c: &Connection,
    session: SessionId,
    project: ProjectId,
    model: &str,
    item: ash_core::ItemId,
    input: &Input,
) -> Result<Option<BranchId>> {
    ensure_session_id_available(c, session)?;
    let receipt: Option<(String, String, BranchId, String, String)> = c.query_row(
        "SELECT project_id,model,branch_id,input_item_id,input_hash FROM session_starts WHERE session_id=?1",
        [session.to_string()], |row| Ok((row.get(0)?, row.get(1)?, id(row, "branch_id")?, row.get(3)?, row.get(4)?)),
    ).optional().map_err(db)?;
    match receipt {
        Some((saved_project, saved_model, branch, saved_item, hash)) => {
            if saved_project != project.to_string()
                || saved_model != model
                || saved_item != item.to_string()
                || hash != start_input_hash(input)?
            {
                return Err(AppError::Conflict.into());
            }
            Ok(Some(branch))
        }
        None => match get_session(c, session) {
            Ok(_) => Err(AppError::Conflict.into()),
            Err(AshError::App(AppError::NotFound)) => Ok(None),
            Err(error) => Err(error),
        },
    }
}

/// Standard non-empty message input, checked before it reaches the writer.
pub(crate) struct ValidatedInput(Input);

impl ValidatedInput {
    pub(crate) fn new(input: Input) -> Result<Self> {
        input.validate()?;
        Ok(Self(input))
    }
}

impl AsRef<Input> for ValidatedInput {
    fn as_ref(&self) -> &Input {
        &self.0
    }
}

pub(crate) struct SessionStart {
    pub(crate) id: SessionId,
    pub(crate) project_id: ProjectId,
    pub(crate) model: String,
    pub(crate) item_id: ash_core::ItemId,
    pub(crate) input: ValidatedInput,
}

pub(crate) fn new_root(
    id: SessionId,
    project_id: ProjectId,
    model: &str,
    profile: ash_agent::Profile,
) -> Session {
    configured_root(
        id,
        project_id,
        ash_agent::AgentConfig::new(
            ash_core::ModelId::new(model),
            Some(profile),
            Some(ash_agent::BASE_INSTRUCTIONS.into()),
        ),
    )
}

pub(crate) fn configured_root(
    id: SessionId,
    project_id: ProjectId,
    config: ash_agent::AgentConfig,
) -> Session {
    let created_at = now();
    Session {
        id,
        project_id,
        parent_id: None,
        root_id: id,
        selected_branch_id: BranchId::new(),
        name: "root".into(),
        title: None,
        config,
        archived: false,
        revision: 0,
        origin: None,
        updated_at: created_at.clone(),
        created_at,
    }
}

fn create_session_once(
    tx: &rusqlite::Transaction<'_>,
    value: &Session,
    workspace: Option<ProjectId>,
) -> Result<bool> {
    match get_session(tx, value.id) {
        Ok(existing) => {
            let selected = workspaces::selected_in(tx, value, workspace)?;
            if workspaces::same_creation(tx, &existing, value, selected)? {
                Ok(false)
            } else {
                Err(AppError::Conflict.into())
            }
        }
        Err(AshError::App(AppError::NotFound)) => {
            create_session_in(tx, value, workspace)?;
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

fn ensure_session_id_available(c: &Connection, id: SessionId) -> Result<()> {
    let deleted: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM session_tombstones WHERE session_id=?1)",
            [id.to_string()],
            |row| row.get(0),
        )
        .map_err(db)?;
    if deleted {
        return Err(AppError::NotFound.into());
    }
    Ok(())
}

fn create_session_in(
    tx: &rusqlite::Transaction<'_>,
    value: &Session,
    workspace: Option<ProjectId>,
) -> Result<()> {
    ensure_session_id_available(tx, value.id)?;
    get_project(tx, value.project_id)?;
    if let Some(parent) = value.parent_id {
        let parent = get_session(tx, parent)?;
        if parent.parent_id.is_some()
            || parent.root_id != value.root_id
            || parent.project_id != value.project_id
        {
            return Err(AppError::Forbidden.into());
        }
    } else if value.root_id != value.id {
        return Err(AppError::Conflict.into());
    }
    tx.execute("INSERT INTO sessions(id,project_id,parent_id,root_id,name,title,config,created_at,selected_branch_id,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?8)", params![value.id.to_string(), value.project_id.to_string(), value.parent_id.map(|v| v.to_string()), value.root_id.to_string(), value.name, value.title, encode(&value.config)?, value.created_at, value.selected_branch_id.to_string()]).map_err(db)?;
    tx.execute(
        "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,?3,1)",
        params![
            value.selected_branch_id.to_string(),
            value.id.to_string(),
            encode(&serde_json::json!({"kind":"root"}))?
        ],
    )
    .map_err(db)?;
    let workspace = workspaces::selected_in(tx, value, workspace)?;
    workspaces::bind_in(tx, value.id, workspace)
}

#[cfg(test)]
mod schema_tests {
    use super::*;

    #[tokio::test]
    async fn tombstoned_session_ids_are_rejected_by_both_creation_paths() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let project = store
            .register_project(directory.path().to_path_buf(), None, None)
            .await
            .unwrap();
        let id = SessionId::new();
        let project_id = project.id;
        let root = move |id| {
            configured_root(
                id,
                project_id,
                ash_agent::AgentConfig::new(ash_core::ModelId::new("fixture/model"), None, None),
            )
        };
        store
            .call(move |c| {
                c.execute(
                    "INSERT INTO session_tombstones VALUES(?1)",
                    [id.to_string()],
                )
                .map_err(db)?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(matches!(
            store.create_session(root(id)).await,
            Err(AshError::App(AppError::NotFound))
        ));
        assert!(matches!(
            store
                .start_session(
                    SessionStart {
                        id,
                        project_id,
                        model: "fixture/model".into(),
                        item_id: ash_core::ItemId::new(),
                        input: ValidatedInput::new("input".into()).unwrap(),
                    },
                    None,
                    move |id, _, _| Ok(root(id)),
                )
                .await,
            Err(AshError::App(AppError::NotFound))
        ));
        assert!(matches!(
            store.session(id).await,
            Err(AshError::App(AppError::NotFound))
        ));
        store.create_session(root(SessionId::new())).await.unwrap();
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn queued_count_seeks_selected_branch_pending_turns() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let plan = store
            .call(|c| {
                query(
                    c,
                    &format!("EXPLAIN QUERY PLAN {QUEUED_COUNT_SQL}"),
                    [SessionId::new().to_string()],
                    |row| row.get::<_, String>(3),
                )
            })
            .await
            .unwrap();
        assert!(
            plan.iter().any(|step| step.starts_with("SEARCH turns ")
                && step.contains(
                    "turns_branch_state (session_id=? AND branch_id=? AND state_kind=?)"
                )),
            "unexpected queued_count plan: {plan:?}"
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn new_databases_use_current_schema_and_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        store.close().await.unwrap();
        let database = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
        let version: i64 = database
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, ash_migrate::CURRENT_SCHEMA_VERSION);
        let bot_tables: i64 = database
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('bots','channel_credentials')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(bot_tables, 2);
        drop(database);
        Store::open(directory.path())
            .await
            .unwrap()
            .close()
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn malformed_migration_sources_are_rejected_without_rewriting_the_database() {
        for version in 27..ash_migrate::CURRENT_SCHEMA_VERSION {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("ash.sqlite3");
            let database = Connection::open(&path).unwrap();
            database
                .execute_batch(&format!(
                    "CREATE TABLE original(value TEXT); INSERT INTO original VALUES('untouched'); PRAGMA user_version={version};"
                ))
                .unwrap();
            drop(database);
            let before = std::fs::read(&path).unwrap();

            let error = Store::open(directory.path())
                .await
                .err()
                .unwrap()
                .to_string();
            assert!(
                error.contains(&format!("unsupported database schema {version}")),
                "schema {version}: {error}"
            );
            assert_eq!(std::fs::read(path).unwrap(), before, "schema {version}");
        }
    }

    #[tokio::test]
    async fn newer_schema_is_rejected_without_suggesting_a_downgrade() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("ash.sqlite3");
        let database = Connection::open(&path).unwrap();
        let version = ash_migrate::CURRENT_SCHEMA_VERSION + 1;
        database
            .pragma_update(None, "user_version", version)
            .unwrap();
        drop(database);
        let before = std::fs::read(&path).unwrap();

        let error = Store::open(directory.path())
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(
            error.contains(&format!(
                "unsupported database schema {version}; see MIGRATING.md"
            )),
            "{error}"
        );
        assert!(!error.contains("ash-migrate"), "{error}");
        assert!(!error.contains("offline migration"), "{error}");
        assert_eq!(std::fs::read(path).unwrap(), before);
    }

    #[tokio::test]
    async fn an_unversioned_database_with_a_view_is_not_empty() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("ash.sqlite3");
        let database = Connection::open(&path).unwrap();
        database
            .execute_batch("CREATE VIEW existing AS SELECT 1;")
            .unwrap();
        drop(database);
        let before = std::fs::read(&path).unwrap();

        let error = Store::open(directory.path())
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(
            error.contains("unrecognized unversioned database schema"),
            "{error}"
        );
        assert_eq!(std::fs::read(path).unwrap(), before);
    }

    #[tokio::test]
    async fn older_goal_schemas_are_rejected_before_recovery() {
        for version in [25, 26] {
            let directory = tempfile::tempdir().unwrap();
            let store = Store::open(directory.path()).await.unwrap();
            store.close().await.unwrap();
            let database = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
            if version == 25 {
                database.execute_batch("DROP TABLE goals").unwrap();
            }
            database
                .execute_batch(&format!("PRAGMA user_version={version};"))
                .unwrap();
            let before: Vec<(String, String)> = {
                let mut statement = database
                    .prepare(
                        "SELECT name,sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name",
                    )
                    .unwrap();
                statement
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                    .unwrap()
                    .collect::<std::result::Result<_, _>>()
                    .unwrap()
            };
            let error = match Store::open(directory.path()).await {
                Err(error) => error.to_string(),
                Ok(_) => panic!("schema {version} was accepted"),
            };
            assert!(
                error.contains(&format!(
                    "unsupported database schema {version}; see MIGRATING.md"
                )),
                "{error}"
            );
            assert_eq!(
                database
                    .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                    .unwrap(),
                version
            );
            let mut statement = database
                .prepare("SELECT name,sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name")
                .unwrap();
            let after: Vec<(String, String)> = statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<std::result::Result<_, _>>()
                .unwrap();
            assert_eq!(before, after);
        }
    }

    #[tokio::test]
    async fn schema_twenty_three_is_rejected_before_recovery() {
        let directory = tempfile::tempdir().unwrap();
        let database = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
        database.execute_batch("CREATE TABLE original(value TEXT); INSERT INTO original VALUES('untouched'); PRAGMA user_version=23;").unwrap();
        let error = match Store::open(directory.path()).await {
            Err(error) => error.to_string(),
            Ok(_) => panic!("schema 23 was accepted"),
        };
        assert!(
            error.contains("unsupported database schema 23; see MIGRATING.md"),
            "{error}"
        );
        assert_eq!(
            database
                .query_row("SELECT value FROM original", [], |row| row
                    .get::<_, String>(0))
                .unwrap(),
            "untouched"
        );
        assert_eq!(
            database
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            23
        );
    }

    #[tokio::test]
    async fn schema_twenty_two_is_rejected_before_recovery() {
        let directory = tempfile::tempdir().unwrap();
        let database = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
        database.execute_batch("CREATE TABLE original(value TEXT); INSERT INTO original VALUES('untouched'); PRAGMA user_version=22;").unwrap();
        let error = match Store::open(directory.path()).await {
            Err(error) => error.to_string(),
            Ok(_) => panic!("schema 22 was accepted"),
        };
        assert!(
            error.contains("unsupported database schema 22; see MIGRATING.md"),
            "{error}"
        );
        assert_eq!(
            database
                .query_row("SELECT value FROM original", [], |row| row
                    .get::<_, String>(0))
                .unwrap(),
            "untouched"
        );
        assert_eq!(
            database
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            22
        );
    }

    #[tokio::test]
    async fn schema_twenty_one_is_rejected_before_recovery() {
        let directory = tempfile::tempdir().unwrap();
        let database = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
        database.execute_batch("CREATE TABLE original(value TEXT); INSERT INTO original VALUES('untouched'); PRAGMA user_version=21;").unwrap();
        let error = match Store::open(directory.path()).await {
            Err(error) => error.to_string(),
            Ok(_) => panic!("schema 21 was accepted"),
        };
        assert!(
            error.contains("unsupported database schema 21; see MIGRATING.md"),
            "{error}"
        );
        assert_eq!(
            database
                .query_row("SELECT value FROM original", [], |row| row
                    .get::<_, String>(0))
                .unwrap(),
            "untouched"
        );
        assert_eq!(
            database
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            21
        );
    }

    #[tokio::test]
    async fn schema_twenty_is_rejected_before_recovery_without_rewriting_data() {
        let directory = tempfile::tempdir().unwrap();
        let database = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
        database
            .execute_batch(
                "CREATE TABLE original(payload TEXT);\n                 INSERT INTO original VALUES('{\"kind\":\"context_baseline\",\"values\":[]}');\n                 PRAGMA user_version=20;",
            )
            .unwrap();
        let error = match Store::open(directory.path()).await {
            Err(error) => error.to_string(),
            Ok(_) => panic!("schema 20 was accepted"),
        };
        assert!(
            error.contains("unsupported database schema 20; see MIGRATING.md"),
            "{error}"
        );
        let version: i64 = database
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 20);
        let payload: String = database
            .query_row("SELECT payload FROM original", [], |row| row.get(0))
            .unwrap();
        assert_eq!(payload, r#"{"kind":"context_baseline","values":[]}"#);
    }

    #[tokio::test]
    async fn bot_worktree_schema_twenty_is_rejected_without_rewriting_data() {
        let directory = tempfile::tempdir().unwrap();
        let database = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
        database
            .execute_batch(
                "CREATE TABLE sessions(id TEXT PRIMARY KEY);\n                 CREATE TABLE bots(session_id TEXT PRIMARY KEY REFERENCES sessions(id));\n                 INSERT INTO sessions VALUES('s');\n                 INSERT INTO bots VALUES('s');\n                 PRAGMA user_version=20;",
            )
            .unwrap();
        let error = match Store::open(directory.path()).await {
            Err(error) => error.to_string(),
            Ok(_) => panic!("Bot-worktree schema 20 was accepted"),
        };
        assert!(
            error.contains("unsupported database schema 20; see MIGRATING.md"),
            "{error}"
        );
        assert_eq!(
            database
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            20
        );
        assert_eq!(
            database
                .query_row("SELECT count(*) FROM bots", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn schema_nineteen_is_rejected_before_recovery_without_rewriting_data() {
        let directory = tempfile::tempdir().unwrap();
        let database = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
        database
            .execute_batch(
                "CREATE TABLE original(payload TEXT);\n                 INSERT INTO original VALUES('{\"kind\":\"context_baseline\",\"values\":[]}');\n                 PRAGMA user_version=19;",
            )
            .unwrap();
        let error = match Store::open(directory.path()).await {
            Err(error) => error.to_string(),
            Ok(_) => panic!("schema 19 was accepted"),
        };
        assert!(
            error.contains("unsupported database schema 19; see MIGRATING.md"),
            "{error}"
        );
        let version: i64 = database
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 19);
        let payload: String = database
            .query_row("SELECT payload FROM original", [], |row| row.get(0))
            .unwrap();
        assert_eq!(payload, r#"{"kind":"context_baseline","values":[]}"#);
    }
}

#[cfg(test)]
mod session_start_tests {
    use super::*;
    use ash_core::{ItemId, TurnState};

    async fn start(
        store: &Store,
        value: &Session,
        item_id: ItemId,
        input: Input,
    ) -> Result<(BranchId, bool)> {
        let value = value.clone();
        store
            .start_session(
                SessionStart {
                    id: value.id,
                    project_id: value.project_id,
                    model: value.config.model.as_str().into(),
                    item_id,
                    input: ValidatedInput::new(input)?,
                },
                None,
                |_, _, _| Ok(value),
            )
            .await
    }

    #[tokio::test]
    async fn start_receipt_replays_original_branch_without_resurrecting_withdrawn_input() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let root = crate::tests::store_root(&store, directory.path()).await;
        let mut proposed = store.session(root).await.unwrap();
        proposed.id = SessionId::new();
        proposed.root_id = proposed.id;
        proposed.selected_branch_id = BranchId::new();
        let id = proposed.id;
        let branch = proposed.selected_branch_id;
        let item = ItemId::new();
        let input: Input = "hello".into();
        assert_eq!(
            start(&store, &proposed, item, input.clone()).await.unwrap(),
            (branch, true)
        );
        let mut changed = store.session(id).await.unwrap();
        changed.config.model = ash_core::ModelId::new("other/model");
        let revision = changed.revision;
        store.update_session(changed, revision).await.unwrap();
        assert_eq!(
            store
                .start_session(
                    SessionStart {
                        id,
                        project_id: proposed.project_id,
                        model: proposed.config.model.as_str().into(),
                        item_id: item,
                        input: ValidatedInput::new(input.clone()).unwrap(),
                    },
                    None,
                    |_, _, _| panic!("replay must skip model validation")
                )
                .await
                .unwrap(),
            (branch, false)
        );
        assert!(matches!(
            store
                .start_session(
                    SessionStart {
                        id,
                        project_id: proposed.project_id,
                        model: "other/model".into(),
                        item_id: item,
                        input: ValidatedInput::new(input.clone()).unwrap(),
                    },
                    None,
                    |_, _, _| panic!("conflicting replay must skip model validation")
                )
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        store.withdraw(id, item).await.unwrap();
        assert_eq!(
            start(&store, &proposed, item, input.clone()).await.unwrap(),
            (branch, false)
        );
        let stored = store.item(item).await.unwrap();
        assert!(matches!(
            store.turn(stored.turn_id).await.unwrap().state,
            TurnState::Withdrawn { .. }
        ));
        assert!(matches!(
            start(&store, &proposed, item, "different".into()).await,
            Err(AshError::App(AppError::Conflict))
        ));
        assert!(matches!(
            start(&store, &proposed, ItemId::new(), input).await,
            Err(AshError::App(AppError::Conflict))
        ));
        store.delete_session(id).await.unwrap();
        let count = store
            .call(move |c| {
                c.query_row(
                    "SELECT count(*) FROM session_starts WHERE session_id=?1",
                    [id.to_string()],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(db)
            })
            .await
            .unwrap();
        assert_eq!(count, 0);
        assert!(matches!(
            start(&store, &proposed, item, "hello".into()).await,
            Err(AshError::App(AppError::NotFound))
        ));
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn starting_deleted_session_without_a_receipt_rejects_before_model_validation() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let id = crate::tests::store_root(&store, directory.path()).await;
        let project_id = store.session(id).await.unwrap().project_id;
        store.delete_session(id).await.unwrap();
        assert!(matches!(
            store
                .start_session(
                    SessionStart {
                        id,
                        project_id,
                        model: "missing".into(),
                        item_id: ItemId::new(),
                        input: ValidatedInput::new("hello".into()).unwrap(),
                    },
                    None,
                    |_, _, _| panic!("deleted ID must not reach model validation")
                )
                .await,
            Err(AshError::App(AppError::NotFound))
        ));
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn failed_submission_rolls_back_new_session_and_existing_session_conflicts() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let root = crate::tests::store_root(&store, directory.path()).await;
        let mut proposed = store.session(root).await.unwrap();
        assert!(matches!(
            start(&store, &proposed, ItemId::new(), "hello".into()).await,
            Err(AshError::App(AppError::Conflict))
        ));
        proposed.id = SessionId::new();
        proposed.root_id = proposed.id;
        proposed.selected_branch_id = BranchId::new();
        let id = proposed.id;
        assert!(start(&store, &proposed, ItemId::new(), "".into())
            .await
            .is_err());
        assert!(matches!(
            store.session(id).await,
            Err(AshError::App(AppError::NotFound))
        ));
        store.close().await.unwrap();
    }
}
