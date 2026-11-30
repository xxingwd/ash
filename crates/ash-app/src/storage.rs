mod bots;
mod branch_order;
mod creation_source;
mod debug_reads;
mod goals;
#[cfg(test)]
mod images;
pub(crate) mod timeline;
pub(crate) mod turn_reads;

mod history_api;
mod operations;
mod read_api;
pub(crate) use read_api::{check_detail_size, SessionFacts};
mod requests;
mod schedules;
pub mod transactions;
#[path = "turn_storage.rs"]
pub(crate) mod turns;
mod workspaces;
use crate::{ArchivedSession, Project, Session, SessionArchiveTarget};
use ash_core::{AppError, AshError, BranchId, Input, ProjectId, SessionId, Usage};
pub(crate) use requests::AgentCreation;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{de::DeserializeOwned, Serialize};
use std::{collections::HashSet, path::Path, sync::Arc, thread};
use tokio::sync::{mpsc, oneshot};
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
#[derive(Clone, Copy)]
pub(crate) enum StartPermission {
    Queued,
    Resume,
}
#[derive(Clone)]
pub(crate) struct Store {
    sender: mpsc::Sender<Job>,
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
fn set_session_archived_in(
    tx: &rusqlite::Transaction<'_>,
    id: SessionId,
    archived: bool,
    expected: u64,
) -> Result<u64> {
    tx.query_row(
        "UPDATE sessions SET archived=?2,revision=revision+1 WHERE id=?1 AND revision=?3 RETURNING revision",
        params![id.to_string(), archived, integer(expected)?],
        |row| natural(row, "revision"),
    )
    .optional()
    .map_err(db)?
    .ok_or(AppError::Conflict.into())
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

impl Store {
    pub async fn open(directory: &Path) -> Result<Self> {
        let directory = directory.to_owned();
        let (sender, mut receiver) = mpsc::channel::<Job>(128);
        let (ready, result) = oneshot::channel();
        thread::Builder::new()
            .name("ash-sqlite".into())
            .spawn(move || {
                let opened = (|| {
                    let lock = ash_migrate::LockedDirectory::acquire(&directory).map_err(db)?;
                    let connection = recover_database(lock.open_database().map_err(db)?)?;
                    Ok::<_, AshError>((connection, lock))
                })();
                match opened {
                    Ok((mut connection, _lock)) => {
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
                        drop(_lock);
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
        Ok(Self { sender })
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
    pub async fn close(&self) -> Result<()> {
        let (reply, result) = oneshot::channel();
        self.sender
            .send(Job::Close(reply))
            .await
            .map_err(|_| AppError::StorageUnavailable)?;
        result.await.map_err(|_| AppError::StorageUnavailable)?;
        Ok(())
    }
    pub async fn project(&self, id: ProjectId) -> Result<Project> {
        self.call(move |c| get_project(c, id)).await
    }
    pub async fn projects(&self) -> Result<Vec<Project>> {
        self.call(|c| {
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
        self.call(move |c| {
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
        self.call(move |c| {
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
    ) -> Result<Project> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            tx.execute("INSERT INTO projects(id,directory,name,sort_order) VALUES(?1,?2,?3,(SELECT coalesce(max(sort_order),-1)+1 FROM projects)) ON CONFLICT(directory) DO UPDATE SET archived=0,name=coalesce(excluded.name,projects.name)", params![ProjectId::new().to_string(), directory.to_string_lossy(), name]).map_err(db)?;
            let result = tx.query_row("SELECT * FROM projects WHERE directory=?1", [directory.to_string_lossy()], project).map_err(db)?;
            tx.commit().map_err(db)?;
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
    pub async fn replay_session_start(
        &self,
        session: SessionId,
        project: ProjectId,
        model: String,
        item: ash_core::ItemId,
        input: Input,
    ) -> Result<Option<BranchId>> {
        self.call(move |c| start_receipt(c, session, project, &model, item, &input))
            .await
    }

    pub async fn start_session(
        &self,
        value: Session,
        item: ash_core::ItemId,
        input: Input,
    ) -> Result<(BranchId, bool)> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let model = value.config.model.as_str();
            if let Some(branch) = start_receipt(&tx, value.id, value.project_id, model, item, &input)? {
                return Ok((branch, false));
            }
            let input_hash = start_input_hash(&input)?;
            create_session_in(&tx, &value, None)?;
            submit_in(&tx, value.selected_branch_id, item, input, ash_core::MessageSource::User, None, ash_core::InputMode::Followup)?;
            tx.execute("INSERT INTO session_starts(session_id,project_id,model,branch_id,input_item_id,input_hash) VALUES(?1,?2,?3,?4,?5,?6)", params![value.id.to_string(), value.project_id.to_string(), model, value.selected_branch_id.to_string(), item.to_string(), input_hash]).map_err(db)?;
            tx.commit().map_err(db)?;
            Ok((value.selected_branch_id, true))
        }).await
    }

    pub async fn create_session(&self, value: Session) -> Result<()> {
        self.create_session_with_workspace(value, None).await
    }
    pub async fn create_session_with_workspace(
        &self,
        value: Session,
        workspace: Option<ProjectId>,
    ) -> Result<()> {
        self.call(move |c| {
            match get_session(c, value.id) {
                Ok(existing) => {
                    let selected = workspaces::selected_in(c, &value, workspace)?;
                    return if workspaces::same_creation(c, &existing, &value, selected)? {
                        Ok(())
                    } else {
                        Err(AppError::Conflict.into())
                    };
                }
                Err(AshError::App(AppError::NotFound)) => {}
                Err(error) => return Err(error),
            }
            let tx = c.transaction().map_err(db)?;
            create_session_in(&tx, &value, workspace)?;
            tx.commit().map_err(db)?;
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
    pub async fn set_optional_preference(&self, key: String, value: Option<String>) -> Result<()> {
        match value {
            Some(value) => self.set_preference(key, value).await,
            None => {
                self.call(move |c| {
                    c.execute("DELETE FROM preferences WHERE key=?1", [key])
                        .map(|_| ())
                        .map_err(db)
                })
                .await
            }
        }
    }
    pub async fn update_session(&self, value: Session, expected: u64) -> Result<()> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            update_session_in(&tx, &value, expected)?;
            tx.commit().map_err(db)
        })
        .await
    }
    pub async fn set_session_archived(
        &self,
        id: SessionId,
        archived: bool,
        expected: u64,
    ) -> Result<SessionId> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let root = get_session(&tx, id)?.root_id;
            set_session_archived_in(&tx, id, archived, expected)?;
            tx.commit().map_err(db)?;
            Ok(root)
        })
        .await
    }
    pub async fn archive_sessions(
        &self,
        project_id: ProjectId,
        targets: Vec<SessionArchiveTarget>,
    ) -> Result<Vec<ArchivedSession>> {
        if targets.is_empty() {
            return Err(AshError::Config("archive batch must not be empty".into()));
        }
        let mut seen = HashSet::with_capacity(targets.len());
        if targets.iter().any(|target| !seen.insert(target.session_id)) {
            return Err(AshError::Config(
                "duplicate session in archive batch".into(),
            ));
        }
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            get_project(&tx, project_id)?;
            let mut archived = Vec::with_capacity(targets.len());
            for target in targets {
                let session = get_session(&tx, target.session_id)?;
                if session.project_id != project_id || session.parent_id.is_some() {
                    return Err(AppError::Forbidden.into());
                }
                if session.archived || session.revision != target.expected_revision {
                    return Err(AppError::Conflict.into());
                }
                let revision =
                    set_session_archived_in(&tx, session.id, true, target.expected_revision)?;
                archived.push(ArchivedSession {
                    session_id: session.id,
                    revision,
                });
            }
            tx.commit().map_err(db)?;
            Ok(archived)
        })
        .await
    }
    /// An explicit session model choice also pins a Bot override, in the same revision transaction.
    pub async fn set_session_model(&self, value: Session, expected: u64) -> Result<()> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            update_session_in(&tx, &value, expected)?;
            tx.execute(
                "UPDATE bots SET model_override=?2 WHERE session_id=?1",
                params![value.id.to_string(), value.config.model.as_str()],
            )
            .map_err(db)?;
            tx.commit().map_err(db)
        })
        .await
    }
    pub async fn delete_session(&self, id: SessionId) -> Result<Vec<Session>> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            tx.execute_batch("PRAGMA defer_foreign_keys=ON;")
                .map_err(db)?;
            get_session(&tx, id)?;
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
            Ok(deleted)
        })
        .await
    }
    pub async fn reorder_project(
        &self,
        id: ProjectId,
        before_project_id: Option<ProjectId>,
    ) -> Result<()> {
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
            tx.commit().map_err(db)
        })
        .await
    }
    pub async fn update_project(
        &self,
        id: ProjectId,
        name: Option<String>,
        archived: bool,
    ) -> Result<Project> {
        self.call(move |c| {
            let changed = c
                .execute(
                    "UPDATE projects SET name=?2,archived=?3 WHERE id=?1",
                    params![id.to_string(), name, archived],
                )
                .map_err(db)?;
            if changed == 0 {
                return Err(AppError::NotFound.into());
            }
            get_project(c, id)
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

impl Store {
    pub async fn item(&self, id: ash_core::ItemId) -> Result<Arc<ash_core::Item>> {
        self.call(move |c| transactions::get_item(c, id).map(Arc::new))
            .await
    }
    pub async fn turn(&self, id: ash_core::TurnId) -> Result<ash_core::Turn> {
        self.call(move |c| transactions::get_turn(c, id)).await
    }
    #[cfg(test)]
    pub async fn items(&self, id: ash_core::TurnId) -> Result<Vec<ash_core::Item>> {
        self.call(move |c| transactions::items(c, id)).await
    }
    #[cfg(test)]
    pub async fn item_exists(&self, id: ash_core::ItemId) -> Result<bool> {
        self.call(move |c| item_exists(c, id)).await
    }
    pub(crate) async fn user_input_target(
        &self,
        branch: BranchId,
        item: ash_core::ItemId,
    ) -> Result<(Session, bool)> {
        self.call(move |c| {
            let branch = transactions::get_branch(c, branch)?;
            let session = get_session(c, branch.session_id)?;
            if bots::bot_thread_owner(c, session.root_id)?.is_some() {
                return Err(AppError::Forbidden.into());
            }
            Ok((session, item_exists(c, item)?))
        })
        .await
    }
    pub async fn branch(&self, id: BranchId) -> Result<ash_core::TurnBranch> {
        self.call(move |c| transactions::get_branch(c, id)).await
    }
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
    pub async fn startable_bots(&self) -> Result<Vec<SessionId>> {
        self.call(|c| {
            let sql = format!(
                "SELECT s.id FROM bots b
                 JOIN sessions s ON s.id=b.session_id
                 LEFT JOIN bot_threads thread ON thread.session_id=b.session_id
                 LEFT JOIN bots owner ON owner.session_id=thread.owner_id
                 WHERE b.enabled=1 AND COALESCE(owner.enabled,1)=1 AND s.archived=0
                 AND EXISTS(SELECT 1 FROM turns t JOIN items i ON i.id=t.first_item_id
                     WHERE t.branch_id=s.selected_branch_id AND t.state_kind='pending'
                     AND json_extract(i.body,'$.submission.original_mode') IN ('followup','steer')
                     AND {}) ORDER BY s.id",
                bots::CHANNEL_INPUT_HAS_LIVE_ROUTE
            );
            query(c, &sql, [], |r| id(r, "id"))
        })
        .await
    }
    pub async fn startable_input_pending(&self, id: BranchId) -> Result<bool> {
        self.call(move |c| {
            let sql = format!(
                "SELECT EXISTS(SELECT 1 FROM turns t JOIN items i ON i.id=t.first_item_id
                 WHERE t.branch_id=:branch AND t.state_kind='pending'
                 AND json_extract(i.body,'$.submission.original_mode') IN ('followup','steer')
                 AND {})",
                bots::CHANNEL_INPUT_HAS_LIVE_ROUTE
            );
            c.query_row(
                &sql,
                rusqlite::named_params! {":branch": id.to_string()},
                |r| r.get(0),
            )
            .map_err(db)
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
                input,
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
            let turn = transactions::finish_in(&tx, id, result, usage, &at)?;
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
        self.call(move |c| {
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
            transactions::withdraw(c, id, &now()).map(Arc::new)
        })
        .await
    }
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
    input: Input,
    source: ash_core::MessageSource,
    reply_to: Option<ash_core::Reference>,
    mode: ash_core::InputMode,
) -> Result<(ash_core::Item, bool)> {
    let existing: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM items WHERE id=?1)",
            [id.to_string()],
            |r| r.get(0),
        )
        .map_err(db)?;
    let title = input
        .title()
        .map(|text| text.chars().take(100).collect::<String>());
    let item = transactions::submit_in(
        tx,
        &transactions::SubmissionRequest {
            branch_id: branch,
            item_id: id,
            turn_id: uuid::Uuid::new_v5(
                &uuid::Uuid::NAMESPACE_OID,
                format!("ash.turn/{id}").as_bytes(),
            )
            .into(),
            input,
            source,
            mode,
            reply_to,
            created_at: now(),
        },
    )?;
    if !existing {
        tx.execute(
            "UPDATE sessions SET title=coalesce(title,?2) WHERE id=?1",
            params![item.session_id.to_string(), title],
        )
        .map_err(db)?;
    }
    Ok((item, !existing))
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
    let deleted: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM session_start_tombstones WHERE session_id=?1)",
            [session.to_string()],
            |row| row.get(0),
        )
        .map_err(db)?;
    if deleted {
        return Err(AppError::NotFound.into());
    }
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

fn create_session_in(
    tx: &rusqlite::Transaction<'_>,
    value: &Session,
    workspace: Option<ProjectId>,
) -> Result<()> {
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
            if version == 27 {
                assert!(
                    error.contains("expected the supported schema27 structure"),
                    "{error}"
                );
            } else {
                assert!(
                    error.contains("could not upgrade") || error.contains("database facts"),
                    "schema {version}: {error}"
                );
            }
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
        let project = proposed.project_id;
        let model = proposed.config.model.as_str().to_owned();
        let item = ItemId::new();
        let input: Input = "hello".into();
        assert_eq!(
            store
                .start_session(proposed.clone(), item, input.clone())
                .await
                .unwrap(),
            (branch, true)
        );
        let mut changed = store.session(id).await.unwrap();
        changed.config.model = ash_core::ModelId::new("other/model");
        let revision = changed.revision;
        store.update_session(changed, revision).await.unwrap();
        assert_eq!(
            store
                .replay_session_start(id, project, model.clone(), item, input.clone())
                .await
                .unwrap(),
            Some(branch)
        );
        assert!(matches!(
            store
                .replay_session_start(id, project, "other/model".into(), item, input.clone())
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        store.withdraw(id, item).await.unwrap();
        assert_eq!(
            store
                .start_session(proposed.clone(), item, input.clone())
                .await
                .unwrap(),
            (branch, false)
        );
        let stored = store.item(item).await.unwrap();
        assert!(matches!(
            store.turn(stored.turn_id).await.unwrap().state,
            TurnState::Withdrawn { .. }
        ));
        assert!(matches!(
            store
                .start_session(proposed.clone(), item, "different".into())
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        assert!(matches!(
            store
                .replay_session_start(id, project, model, ItemId::new(), input)
                .await,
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
            store.start_session(proposed, item, "hello".into()).await,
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
            store
                .start_session(proposed.clone(), ItemId::new(), "hello".into())
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        proposed.id = SessionId::new();
        proposed.root_id = proposed.id;
        proposed.selected_branch_id = BranchId::new();
        let id = proposed.id;
        assert!(store
            .start_session(proposed, ItemId::new(), "".into())
            .await
            .is_err());
        assert!(matches!(
            store.session(id).await,
            Err(AshError::App(AppError::NotFound))
        ));
        store.close().await.unwrap();
    }
}
