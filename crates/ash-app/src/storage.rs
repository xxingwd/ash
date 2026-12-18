mod bots;
mod dispatch;
pub(crate) use dispatch::DispatchState;
pub(crate) mod agent_messages;
mod agent_tools;
mod background;
mod bot_delete;
pub(crate) mod bot_management;
pub(crate) mod catalog;
pub(crate) mod collaboration;
mod flat_preview;
mod members;
mod schedule_runs;
mod schedules;
pub mod session;
pub(crate) mod session_access;
mod session_controls;
mod session_retirement;
mod startup;
mod workspaces;
pub(crate) mod write;
use crate::{session_publication::OpeningCatalog, Project, Session};
use ash_core::{AppError, AshError, BranchId, ProjectId, SessionId};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{de::DeserializeOwned, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
};
use tokio::sync::{mpsc, oneshot, RwLock};
use write::commit_staged;
pub(crate) type Result<T> = std::result::Result<T, AshError>;
pub(super) fn db(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> AshError {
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
fn id<T: std::str::FromStr>(row: &Row<'_>, column: impl rusqlite::RowIndex) -> rusqlite::Result<T>
where
    T::Err: std::error::Error + Send + Sync + 'static,
{
    row.get::<_, String>(column)?.parse().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}
fn optional_id<T: std::str::FromStr>(
    row: &Row<'_>,
    column: impl rusqlite::RowIndex,
) -> rusqlite::Result<Option<T>>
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
fn natural(row: &Row<'_>, column: impl rusqlite::RowIndex) -> rusqlite::Result<u64> {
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
// Keep the projection and decoder together. Resolving each column by name
// scans the statement metadata for every field of every catalog row.
const SESSION_FIELDS: &str = "s.id, s.project_id, s.parent_id, s.root_id, s.selected_branch_id,
    s.name, s.title, s.config, s.origin, s.archived, s.revision, s.created_at, s.updated_at";

fn session(row: &Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: id(row, 0)?,
        project_id: id(row, 1)?,
        parent_id: optional_id(row, 2)?,
        root_id: id(row, 3)?,
        selected_branch_id: id(row, 4)?,
        name: row.get(5)?,
        title: row.get(6)?,
        config: decode(row.get(7)?)?,
        origin: row.get::<_, Option<String>>(8)?.map(decode).transpose()?,
        archived: row.get(9)?,
        revision: natural(row, 10)?,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    })
}
type Work = Box<dyn FnOnce(&mut Connection, &mut startup::Owners) + Send>;
enum Job {
    Run(Work),
    OpenCatalog {
        control: Arc<parking_lot::RwLock<LiveControl>>,
        reply: oneshot::Sender<Result<OpeningCatalog>>,
    },
    Close(oneshot::Sender<()>),
}
fn run_jobs(
    connection: &mut Connection,
    mut receiver: mpsc::Receiver<Job>,
) -> Option<oneshot::Sender<()>> {
    let mut owners = startup::Owners::default();
    let mut next = None;
    loop {
        match next.take().or_else(|| receiver.blocking_recv()) {
            Some(Job::OpenCatalog { control, reply }) => {
                let flags = control.read();
                if flags.shutdown {
                    let _ = reply.send(Err(AppError::StorageUnavailable.into()));
                    continue;
                }
                let opening = catalog::open(connection, &mut owners, &flags);
                // Only adjacent opens share this cut. Never look past a write or
                // wait for another request while holding the stop barrier.
                if let Ok(first) = &opening {
                    for _ in 0..receiver.len() {
                        let Ok(job) = receiver.try_recv() else { break };
                        let Job::OpenCatalog { reply, .. } = job else {
                            next = Some(job);
                            break;
                        };
                        let result = owners.catalog().and_then(|catalog| {
                            catalog.lock().reopen(first.snapshot()).map_err(Into::into)
                        });
                        let _ = reply.send(result);
                    }
                }
                drop(flags);
                owners.flush_detail(connection, &control);
                let _ = reply.send(opening);
            }
            Some(Job::Run(work)) => {
                work(connection, &mut owners);
                if !connection.is_autocommit() {
                    return None;
                }
            }
            Some(Job::Close(reply)) => return Some(reply),
            None => return None,
        }
    }
}

/// Volatile barriers only; durable dispatch admission remains in SQLite.
#[derive(Default, Clone)]
pub(crate) struct LiveControl {
    pub(crate) scopes: HashSet<SessionId>,

    pub(crate) pending_stops: HashSet<SessionId>,
    pub(crate) stop_settled: std::collections::HashMap<SessionId, StopCompletion>,
    pub(crate) shutdown: bool,
}
impl LiveControl {
    pub(crate) fn is_stopping(&self, session: &Session) -> bool {
        self.is_stopping_scope(session.id, session.root_id)
    }
    pub(crate) fn is_stopping_scope(&self, session: SessionId, root: SessionId) -> bool {
        self.shutdown || self.scopes.contains(&session) || self.scopes.contains(&root)
    }
}
#[derive(Clone, Default)]
pub(crate) struct StopCompletion {
    pub(crate) settled: ash_core::CancellationToken,
}
#[derive(Clone)]
enum Database {
    File(Arc<RwLock<Option<ash_migrate::LockedDirectory>>>),
    Preview(PathBuf),
    #[cfg(any(test, feature = "session-test-fixture"))]
    Memory,
}

impl Database {
    fn workspace_root(&self) -> Result<Option<PathBuf>> {
        match self {
            Self::File(directory) => {
                let access = directory.blocking_read();
                let lock = access.as_ref().ok_or(AppError::StorageUnavailable)?;
                Ok(Some(lock.path().to_owned()))
            }
            Self::Preview(path) => Ok(Some(path.clone())),
            #[cfg(any(test, feature = "session-test-fixture"))]
            Self::Memory => Ok(None),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Store {
    sender: mpsc::Sender<Job>,
    #[cfg(target_os = "linux")]
    pub(crate) agent_terminals: crate::agent_terminal::AgentTerminalSessions,
    pub(crate) input_changes: Arc<dispatch::InputChanges>,
    pub(crate) drain_waits: Arc<dispatch::DrainWaits>,
    pub(crate) schedule_tokens:
        Arc<parking_lot::Mutex<std::collections::HashMap<uuid::Uuid, ash_core::CancellationToken>>>,
    pub(crate) shutdown: ash_core::CancellationToken,
    pub(crate) control: Arc<parking_lot::RwLock<LiveControl>>,
    database: Database,
    pub(crate) model_save: Arc<tokio::sync::Mutex<()>>,
}
const LISTED_PROJECTS_SQL: &str = "SELECT p.* FROM projects p WHERE (
    NOT EXISTS(SELECT 1 FROM bot_workspaces w WHERE w.project_id=p.id)
    OR EXISTS(SELECT 1 FROM sessions s WHERE s.project_id=p.id AND s.parent_id IS NULL
        AND NOT EXISTS(SELECT 1 FROM bots b WHERE b.session_id=s.id))
)";
impl Store {
    pub(crate) async fn open_item(directory: PathBuf) -> Result<Self> {
        Self::open_worker(directory, |lock| {
            let connection = lock.open_item_database().map_err(|error| {
                AshError::Config(format!("could not open Item database: {error}").into())
            })?;
            connection
                .execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;")
                .map_err(db)?;
            Ok(connection)
        })
        .await
    }

    async fn open_worker(
        path: PathBuf,
        open: impl FnOnce(&ash_migrate::LockedDirectory) -> Result<Connection> + Send + 'static,
    ) -> Result<Self> {
        let directory = Arc::new(RwLock::new(None));
        let owner = directory.clone();
        let (sender, receiver) = mpsc::channel::<Job>(128);
        let (ready, result) = oneshot::channel();
        thread::Builder::new()
            .name("ash-sqlite".into())
            .spawn(move || {
                let opened = (|| {
                    let lock = ash_migrate::LockedDirectory::acquire(&path).map_err(db)?;
                    let connection = open(&lock)?;
                    Ok::<_, AshError>((connection, lock))
                })();
                match opened {
                    Ok((mut connection, lock)) => {
                        *owner.blocking_write() = Some(lock);
                        let closed = if ready.send(Ok(())).is_ok() {
                            run_jobs(&mut connection, receiver)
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
        Ok(Self::from_worker(sender, Database::File(directory)))
    }

    fn from_worker(sender: mpsc::Sender<Job>, database: Database) -> Self {
        Self {
            sender,
            #[cfg(target_os = "linux")]
            agent_terminals: Default::default(),
            input_changes: Default::default(),
            drain_waits: Default::default(),

            schedule_tokens: Default::default(),

            database,

            shutdown: Default::default(),
            control: Default::default(),

            model_save: Default::default(),
        }
    }
    #[cfg(any(test, feature = "session-test-fixture"))]
    pub(crate) fn in_memory_fixture(
        mut connection: Connection,
    ) -> (Self, std::thread::JoinHandle<Connection>) {
        let (sender, receiver) = mpsc::channel(8);
        let worker = std::thread::spawn(move || {
            if let Some(reply) = run_jobs(&mut connection, receiver) {
                let _ = reply.send(());
            }
            connection
        });
        (Self::from_worker(sender, Database::Memory), worker)
    }

    pub(crate) async fn read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let Database::File(directory) = &self.database else {
            return self.call(move |c| work(c)).await;
        };
        let access = directory.clone().read_owned().await;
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
    pub async fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.writer_call(move |connection, _| work(connection))
            .await
    }
    async fn writer_call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection, &mut startup::Owners) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, result) = oneshot::channel();
        let control = self.control.clone();
        self.sender
            .send(Job::Run(Box::new(move |connection, owners| {
                let outcome = work(connection, owners);
                let outcome = if connection.is_autocommit() {
                    owners.flush_detail(connection, &control);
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
    pub async fn session(&self, id: SessionId) -> Result<Session> {
        self.call(move |c| get_session(c, id)).await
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
        let read = move |c: &Connection| {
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
        };
        self.read(read).await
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
fn get_session(c: &Connection, id: SessionId) -> Result<Session> {
    c.query_row(
        &format!("SELECT {SESSION_FIELDS} FROM sessions s WHERE id=?1"),
        [id.to_string()],
        session,
    )
    .optional()
    .map_err(db)?
    .ok_or(AppError::NotFound.into())
}
fn query<T, P: rusqlite::Params>(
    c: &Connection,
    sql: &str,
    params: P,
    read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut statement = c.prepare(sql).map_err(db)?;
    let rows = statement.query_map(params, read).map_err(db)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db)
}

// Branch IDs already belong to one session; the session predicate lets SQLite seek
// directly to the selected branch's pending turns in turns_branch_state.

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

#[cfg(target_os = "linux")]
impl Store {
    pub(crate) async fn reserve_agent_terminal(
        &self,
        context: ash_core::ToolContext,
        log_root: PathBuf,
        launch_shell: Arc<Path>,
    ) -> std::result::Result<crate::agent_terminal::Registration, ash_core::ToolError> {
        let store = self.clone();
        self.writer_call(move |c, owners| {
            let flags = store.control.read();
            let session = get_session(c, context.session_id)?;
            if flags.shutdown || flags.is_stopping(&session) || context.cancellation.is_cancelled()
            {
                return Err(ash_core::AshError::Cancelled);
            }
            let owner = owners
                .sessions()?
                .active
                .get(&session.id)
                .ok_or(AppError::Forbidden)?;
            if owner
                .publication
                .execution()
                .map(|e| ash_core::TurnId::from(e.0))
                != Some(context.turn_id)
            {
                return Err(AppError::Forbidden.into());
            }
            Ok(store
                .agent_terminals
                .reserve(session.id, session.root_id, &log_root, launch_shell))
        })
        .await
        .map_err(|error| match error {
            ash_core::AshError::Cancelled => ash_core::ToolError::Cancelled,
            other => ash_core::ToolError::Execution(other.to_string()),
        })?
    }
}
