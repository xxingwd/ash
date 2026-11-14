mod bots;
mod images;
mod messages;
mod operations;
mod requests;
use crate::{Project, Session};
use ash_core::{
    AppError, AshError, Branch, BranchId, Input, Message, MessageId, MessageRef, MessageResult,
    Part, PartId, ProjectId, SessionId, Usage,
};
pub(crate) use requests::AgentCreation;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{de::DeserializeOwned, Serialize};
use std::{fs::OpenOptions, path::Path, sync::Arc, thread};
use tokio::sync::{mpsc, oneshot};
pub(crate) enum InputPromotion {
    Changed(Box<Message>),
    Replay,
}
pub(crate) type Result<T> = std::result::Result<T, AshError>;
const SCHEMA: &str = r#"
BEGIN IMMEDIATE;
CREATE TABLE projects(id TEXT PRIMARY KEY,directory TEXT NOT NULL UNIQUE,name TEXT,archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN(0,1)),sort_order INTEGER NOT NULL DEFAULT 0);
CREATE TABLE preferences(key TEXT PRIMARY KEY,value TEXT NOT NULL);
CREATE TABLE sessions(
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES projects(id),
 parent_id TEXT REFERENCES sessions(id),root_id TEXT NOT NULL REFERENCES sessions(id) DEFERRABLE INITIALLY DEFERRED,
 selected_branch_id TEXT NOT NULL,name TEXT NOT NULL,title TEXT,config TEXT NOT NULL,
 archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN(0,1)),revision INTEGER NOT NULL DEFAULT 0,origin TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL,
 FOREIGN KEY(selected_branch_id,id) REFERENCES branches(id,session_id) DEFERRABLE INITIALLY DEFERRED,
 CHECK((parent_id IS NULL AND id=root_id) OR (parent_id IS NOT NULL AND id!=root_id AND id!=parent_id))
);
CREATE INDEX sessions_project ON sessions(project_id,id);
CREATE INDEX sessions_root ON sessions(root_id,id);
"#;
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
// Closing a descriptor alone leaves flock held by a child between fork and exec.
// Explicit unlock also releases inherited references before shutdown is acknowledged.
struct DirectoryLock(std::fs::File);
impl Drop for DirectoryLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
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
        tx.execute("UPDATE branches SET provider_floor=coalesce((SELECT depth FROM messages WHERE id=branches.head_message_id),-1) WHERE session_id=?1", [value.id.to_string()]).map_err(db)?;
    }
    let changed = tx.execute("UPDATE sessions SET config=?2,archived=?3,title=?4,revision=revision+1 WHERE id=?1 AND revision=?5", params![value.id.to_string(), encode(&value.config)?, value.archived, value.title, integer(expected)?]).map_err(db)?;
    if changed != 1 {
        return Err(AppError::Conflict.into());
    }
    Ok(())
}
impl Store {
    pub async fn confirmed_text(
        &self,
        id: MessageId,
        parts: Vec<PartId>,
    ) -> Result<Vec<(PartId, String)>> {
        self.call(move |c| messages::confirmed_text(c, id, &parts))
            .await
    }
    pub async fn open(directory: &Path) -> Result<Self> {
        let directory = directory.to_owned();
        let (sender, mut receiver) = mpsc::channel::<Job>(128);
        let (ready, result) = oneshot::channel();
        thread::Builder::new()
            .name("ash-sqlite".into())
            .spawn(move || {
                let opened = (|| {
                    std::fs::create_dir_all(&directory)?;
                    let directory = directory.canonicalize()?;
                    let lock = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(directory.join("ash.lock"))?;
                    lock.try_lock().map_err(|e| db(format!("data directory is already in use: {e}")))?;
                    let lock = DirectoryLock(lock);
                    let mut connection = Connection::open(directory.join("ash.sqlite3")).map_err(db)?;
                    connection.busy_timeout(std::time::Duration::from_secs(2)).map_err(db)?;
                    let version: i64 = connection.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(db)?;
                    if version == 0 {
                        let count: i64 = connection.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'", [], |r| r.get(0)).map_err(db)?;
                        if count != 0 { return Err(db("unrecognized database schema")); }
                        connection.execute_batch(&[SCHEMA, messages::SCHEMA, bots::SCHEMA, operations::SCHEMA, "PRAGMA user_version=23; COMMIT;"].concat()).map_err(db)?;
                    } else if version == 20 {
                        // A web schema 20 has no Bot tables. The Bot worktree used
                        // schema 20 for a different layout, so never pass it to the
                        // web migration or recovery as if it were compatible.
                        let bot_schema: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='bots')", [], |r| r.get(0)).map_err(db)?;
                        return Err(db(if bot_schema {
                            "schema 20 with Bot tables is a Bot-worktree database, not the main web schema 20; schema 21 does not import Bot-worktree data. Keep it in a separate data directory or reconcile it manually; see MIGRATING.md"
                        } else {
                            "schema 20 requires migration before opening; stop Ash and run scripts/migrate-schema21.py --data-dir <dir> (preview first, then --apply); see MIGRATING.md"
                        }));
                    } else if version == 21 {
                        return Err(db("schema 21 requires migration before opening; stop Ash and run scripts/migrate-schema22.py --data-dir <dir> (preview first, then --apply); see MIGRATING.md"));
                    } else if version == 22 {
                        return Err(db("schema 22 requires migration before opening; stop Ash and run scripts/migrate-schema23.py --data-dir <dir> (preview first, then --apply); see MIGRATING.md"));
                    } else if version != 23 {
                        return Err(db(format!("unsupported schema version {version}; expected 23 (upgrade in order: scripts/migrate-schema20.py for schema 19, then scripts/migrate-schema21.py for schema 20, then scripts/migrate-schema22.py for schema 21, then scripts/migrate-schema23.py for schema 22; see MIGRATING.md)")));
                    }
                    connection.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;").map_err(db)?;
                    messages::recover(&mut connection, &now())?;
                    bots::recover(&mut connection, &now())?;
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
        self.call(|c| query(c, "SELECT * FROM projects ORDER BY sort_order", [], project))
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
        self.call(move |c| query(c, "SELECT * FROM sessions WHERE (?1 IS NULL OR project_id=?1) AND (?2 IS NULL OR root_id=?2) ORDER BY id", params![project.map(|v| v.to_string()), root.map(|v| v.to_string())], session)).await
    }
    pub async fn create_session(&self, value: Session) -> Result<()> {
        self.call(move |c| {
            match get_session(c, value.id) {
                Ok(existing) => {
                    return if existing.project_id == value.project_id
                        && existing.parent_id == value.parent_id
                        && existing.root_id == value.root_id
                        && existing.origin == value.origin
                        && existing.config == value.config
                    {
                        Ok(())
                    } else {
                        Err(AppError::Conflict.into())
                    }
                }
                Err(AshError::App(AppError::NotFound)) => {}
                Err(error) => return Err(error),
            }
            let tx = c.transaction().map_err(db)?;
            create_session_in(&tx, &value)?;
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

impl Store {
    pub async fn debug_messages(
        &self,
        session: SessionId,
        branch: Option<BranchId>,
        before: Option<MessageId>,
    ) -> Result<crate::DebugPage> {
        self.call(move |c| messages::debug_messages(c, session, branch, before))
            .await
    }

    pub async fn message(&self, id: MessageId) -> Result<Arc<Message>> {
        self.call(move |c| messages::message(c, id).map(Arc::new))
            .await
    }
    pub async fn public_message(
        &self,
        session: SessionId,
        message: MessageId,
    ) -> Result<Arc<crate::MessageView>> {
        self.call(move |c| messages::public_message(c, session, message))
            .await
    }
    pub async fn history_page(
        &self,
        session: SessionId,
        branch: BranchId,
        position: crate::HistoryPosition,
        limit: crate::HistoryLimit,
    ) -> Result<crate::HistoryPage> {
        self.call(move |c| messages::history_page(c, session, branch, position, limit))
            .await
    }
    pub async fn process_page(
        &self,
        session: SessionId,
        message: MessageId,
        position: crate::ProcessPosition,
        temporary: Vec<crate::PartMetadata>,
    ) -> Result<crate::ProcessPage> {
        self.call(move |c| messages::process_page(c, session, message, position, &temporary))
            .await
    }
    pub async fn tool_input(
        &self,
        session: SessionId,
        message: MessageId,
        part: ash_core::PartId,
    ) -> Result<serde_json::Value> {
        self.call(move |c| messages::tool_input(c, session, message, part))
            .await
    }
    pub async fn tool_result(
        &self,
        session: SessionId,
        message: MessageId,
        part: ash_core::PartId,
    ) -> Result<crate::ToolResultResponse> {
        self.call(move |c| messages::tool_result(c, session, message, part))
            .await
    }
    pub async fn queue_page(
        &self,
        session: SessionId,
        branch: BranchId,
        after: Option<ash_core::QueueOrder>,
    ) -> Result<crate::QueuePage> {
        self.call(move |c| messages::queue_page(c, session, branch, after))
            .await
    }
    pub async fn communication_page(
        &self,
        root: SessionId,
        before: Option<MessageId>,
    ) -> Result<crate::CommunicationPage> {
        self.call(move |c| messages::communication_page(c, root, before))
            .await
    }
    pub async fn attachment(
        &self,
        session: SessionId,
        message: MessageId,
        part: PartId,
        position: u32,
    ) -> Result<crate::Attachment> {
        self.call(move |c| messages::attachment(c, session, message, part, position))
            .await
    }
    pub async fn startable_input_pending(&self, branch: BranchId) -> Result<bool> {
        self.call(move |c| c.query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE branch_id=?1 AND delivery_kind='queued' AND input_mode IN ('followup','steer'))", [branch.to_string()], |r| r.get(0)).map_err(db)).await
    }
    pub async fn message_exists(&self, id: MessageId) -> Result<bool> {
        self.call(move |c| messages::message_exists(c, id)).await
    }
    pub async fn promote_input(
        &self,
        branch: BranchId,
        input: MessageId,
        execution: MessageId,
    ) -> Result<InputPromotion> {
        self.call(move |c| messages::promote_input(c, branch, input, execution))
            .await
    }
    pub async fn input_receivable(&self, branch: BranchId, execution: MessageId) -> Result<bool> {
        self.call(move |c| messages::input_receivable(c, branch, execution))
            .await
    }
    pub async fn inbox(&self, branch: BranchId) -> Result<Vec<Arc<Message>>> {
        self.call(move |c| {
            Ok(messages::inbox(c, branch)?
                .into_iter()
                .map(Arc::new)
                .collect())
        })
        .await
    }
    pub async fn public_inputs(
        &self,
        session: SessionId,
        ids: Vec<MessageId>,
    ) -> Result<Vec<Arc<crate::MessageView>>> {
        self.call(move |c| messages::public_inputs(c, session, ids))
            .await
    }
    pub async fn input_messages(&self, ids: Vec<MessageId>) -> Result<Vec<Message>> {
        self.call(move |c| messages::input_messages(c, ids)).await
    }
    pub async fn branches(&self, session: SessionId) -> Result<Vec<Branch>> {
        self.call(move |c| messages::branches(c, session)).await
    }
    pub async fn branch(&self, id: BranchId) -> Result<Branch> {
        self.call(move |c| messages::branch(c, id)).await
    }
    pub async fn history(&self, id: BranchId) -> Result<Vec<Arc<Message>>> {
        self.call(move |c| {
            Ok(messages::history(c, id)?
                .into_iter()
                .map(Arc::new)
                .collect())
        })
        .await
    }
    pub async fn context(&self, id: BranchId) -> Result<Vec<Message>> {
        self.call(move |c| messages::context(c, id)).await
    }
    #[cfg(test)]
    pub async fn pending(&self, id: BranchId) -> Result<Vec<Arc<Message>>> {
        self.call(move |c| {
            Ok(messages::pending(c, id)?
                .into_iter()
                .map(Arc::new)
                .collect())
        })
        .await
    }
    #[cfg(test)]
    pub async fn communications(&self, root: SessionId) -> Result<Vec<Arc<Message>>> {
        self.call(move |c| messages::communications(c, root)).await
    }
    #[cfg(test)]
    pub async fn send(
        &self,
        branch_id: BranchId,
        id: MessageId,
        input: Input,
        source: Option<MessageRef>,
        reply_to: Option<MessageRef>,
    ) -> Result<(Arc<Message>, bool)> {
        self.send_mode(
            branch_id,
            id,
            input,
            source,
            reply_to,
            ash_core::InputMode::Followup,
        )
        .await
    }
}
pub(super) fn submit_in(
    tx: &rusqlite::Transaction<'_>,
    branch_id: BranchId,
    id: MessageId,
    input: Input,
    origin: ash_core::InputOrigin,
    reply_to: Option<MessageRef>,
    mode: ash_core::InputMode,
) -> Result<(Message, bool)> {
    let title = input
        .title()
        .map(|text| text.chars().take(100).collect::<String>());
    let submitted = messages::enqueue_in(
        tx,
        messages::Submission {
            mode,
            id,
            branch_id,
            input,
            origin,
            reply_to,
            created_at: now(),
        },
    )?;
    if submitted.inserted {
        tx.execute(
            "UPDATE sessions SET title=coalesce(title,?2) WHERE id=?1",
            params![submitted.message.session_id.to_string(), title],
        )
        .map_err(db)?;
    }
    Ok((submitted.message, submitted.inserted))
}
impl Store {
    pub async fn send_mode(
        &self,
        branch_id: BranchId,
        id: MessageId,
        input: Input,
        source: Option<MessageRef>,
        reply_to: Option<MessageRef>,
        mode: ash_core::InputMode,
    ) -> Result<(Arc<Message>, bool)> {
        self.call(move |c| {
            if let Some(reply) = &reply_to {
                let canonical = messages::message(c, reply.message_id)?;
                if canonical.session_id != reply.session_id
                    || reply
                        .part_id
                        .is_some_and(|id| !canonical.parts.iter().any(|p| p.id == id))
                {
                    return Err(AppError::Conflict.into());
                }
            }
            let tx = c.transaction().map_err(db)?;
            let (message, inserted) = submit_in(
                &tx,
                branch_id,
                id,
                input,
                source.map_or(ash_core::InputOrigin::User, |source| {
                    ash_core::InputOrigin::Agent { source }
                }),
                reply_to,
                mode,
            )?;
            tx.commit().map_err(db)?;
            Ok((Arc::new(message), inserted))
        })
        .await
    }
    #[cfg(test)]
    pub async fn claim(&self, branch: BranchId) -> Result<Option<(Arc<Message>, Arc<Message>)>> {
        self.claim_authorized(branch, StartPermission::Resume).await
    }
    pub async fn claim_authorized(
        &self,
        branch: BranchId,
        permission: StartPermission,
    ) -> Result<Option<(Arc<Message>, Arc<Message>)>> {
        self.call(move |c| {
            Ok(
                messages::claim_authorized(c, branch, MessageId::new(), now(), permission)?
                    .map(|(i, a)| (Arc::new(i), Arc::new(a))),
            )
        })
        .await
    }
    pub async fn compact(&self, branch: BranchId) -> Result<Arc<Message>> {
        self.call(move |c| messages::compact(c, branch).map(Arc::new))
            .await
    }
    pub async fn confirm(
        &self,
        id: MessageId,
        parts: impl Into<Arc<[Part]>>,
        usage: Usage,
        consumed: Vec<(MessageId, PartId)>,
    ) -> Result<Arc<[Part]>> {
        let parts = parts.into();
        self.call(move |c| {
            messages::confirm_batch(
                c,
                id,
                parts,
                usage,
                &consumed
                    .into_iter()
                    .map(|(input, part)| messages::Consumption { input, part })
                    .collect::<Vec<_>>(),
            )
        })
        .await
    }
    #[cfg(test)]
    pub async fn finish(
        &self,
        id: MessageId,
        result: MessageResult,
        usage: Usage,
    ) -> Result<Arc<Message>> {
        self.finish_execution(id, result, usage)
            .await
            .map(|(message, _)| message)
    }
    pub async fn finish_execution(
        &self,
        id: MessageId,
        result: MessageResult,
        usage: Usage,
    ) -> Result<(Arc<Message>, Option<Arc<Message>>)> {
        self.call(move |c| {
            messages::finish_header(c, id, result, now(), usage)
                .map(|(message, notice)| (Arc::new(message), notice.map(Arc::new)))
        })
        .await
    }
    pub async fn withdraw(&self, session: SessionId, id: MessageId) -> Result<Arc<Message>> {
        self.call(move |c| messages::withdraw(c, session, id, now()).map(Arc::new))
            .await
    }
    pub async fn fork(
        &self,
        session: SessionId,
        id: BranchId,
        after: Option<MessageId>,
        revision: u64,
    ) -> Result<Branch> {
        self.call(move |c| messages::fork(c, session, id, after, revision))
            .await
    }
    pub async fn regenerate(
        &self,
        assistant: MessageId,
        branch: BranchId,
        input: MessageId,
        revision: u64,
    ) -> Result<(Branch, Arc<Message>, bool)> {
        self.call(move |c| {
            let (b, v) = messages::regenerate(c, assistant, branch, input, revision, now())?;
            Ok((b, Arc::new(v.message), v.inserted))
        })
        .await
    }
    pub async fn edit(
        &self,
        user: MessageId,
        branch: BranchId,
        revision: u64,
    ) -> Result<(Branch, Input)> {
        self.call(move |c| messages::edit(c, user, branch, revision))
            .await
    }
    pub async fn select_branch(
        &self,
        session: SessionId,
        branch: BranchId,
        revision: u64,
    ) -> Result<Branch> {
        self.call(move |c| messages::select(c, session, branch, revision))
            .await
    }
    pub async fn queued_count(&self, session: SessionId) -> Result<usize> {
        self.call(move|c|c.query_row("SELECT count(*) FROM messages WHERE branch_id=(SELECT selected_branch_id FROM sessions WHERE id=?1) AND delivery_kind='queued'",[session.to_string()],|r|r.get::<_,u32>(0)).map(|v|v as usize).map_err(db)).await
    }
    pub async fn last_result(&self, session: SessionId) -> Result<Option<MessageResult>> {
        self.call(move|c|c.query_row("SELECT result FROM messages WHERE id=(SELECT head_message_id FROM branches WHERE id=(SELECT selected_branch_id FROM sessions WHERE id=?1))",[session.to_string()],|r|r.get::<_,Option<String>>(0)?.map(decode).transpose()).optional().map(|v|v.flatten()).map_err(db)).await
    }
    pub async fn usage(&self, session: SessionId) -> Result<Usage> {
        self.call(move|c|c.query_row("SELECT coalesce(sum(input_tokens),0) input_tokens,coalesce(sum(output_tokens),0) output_tokens,coalesce(sum(generation_ms),0) generation_ms FROM messages WHERE session_id=?1",[session.to_string()],|r|Ok(Usage{input_tokens:natural(r,"input_tokens")?,output_tokens:natural(r,"output_tokens")?,generation_ms:natural(r,"generation_ms")?})).map_err(db)).await
    }
    pub async fn head_preview(&self, session: SessionId) -> Result<Option<crate::StepPreview>> {
        self.call(move |c| messages::head_preview(c, session)).await
    }
    pub async fn copy_session(&self, source: SessionId, destination: SessionId) -> Result<()> {
        self.call(move |c| messages::copy(c, source, destination))
            .await
    }
}
impl Store {
    pub async fn prepare_branch(
        &self,
        session: SessionId,
        action: crate::domain::BranchAction,
        revision: u64,
    ) -> Result<crate::domain::BranchPreparation> {
        self.call(move |c| messages::prepare_branch(c, session, &action, revision))
            .await
    }
}

fn create_session_in(tx: &rusqlite::Transaction<'_>, value: &Session) -> Result<()> {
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
    messages::create_root(tx, &Branch::root(value.selected_branch_id, value.id))?;
    Ok(())
}

#[cfg(test)]
mod schema_tests {
    use super::*;

    #[tokio::test]
    async fn new_databases_use_schema_twenty_three_and_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        store.close().await.unwrap();
        let database = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
        let version: i64 = database
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 23);
        let bots: i64 = database
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='bots'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(bots, 1);
        drop(database);
        Store::open(directory.path())
            .await
            .unwrap()
            .close()
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn schema_twenty_two_requires_explicit_migration_before_recovery() {
        let directory = tempfile::tempdir().unwrap();
        let database = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
        database.execute_batch("CREATE TABLE original(value TEXT); INSERT INTO original VALUES('untouched'); PRAGMA user_version=22;").unwrap();
        let error = match Store::open(directory.path()).await {
            Err(error) => error.to_string(),
            Ok(_) => panic!("schema 22 was accepted"),
        };
        assert!(error.contains("migrate-schema23.py"), "{error}");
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
    async fn schema_twenty_one_requires_explicit_migration_before_recovery() {
        let directory = tempfile::tempdir().unwrap();
        let database = Connection::open(directory.path().join("ash.sqlite3")).unwrap();
        database.execute_batch("CREATE TABLE original(value TEXT); INSERT INTO original VALUES('untouched'); PRAGMA user_version=21;").unwrap();
        let error = match Store::open(directory.path()).await {
            Err(error) => error.to_string(),
            Ok(_) => panic!("schema 21 was accepted"),
        };
        assert!(error.contains("migrate-schema22.py"), "{error}");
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
        assert!(error.contains("schema 20"), "{error}");
        assert!(error.contains("migrate-schema21.py"), "{error}");
        assert!(!error.contains("migrate-schema20.py"), "{error}");
        assert!(!error.contains("Bot-worktree"), "{error}");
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
    async fn bot_worktree_schema_twenty_is_rejected_separately() {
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
        assert!(error.contains("Bot-worktree"), "{error}");
        assert!(!error.contains("migrate-schema21.py"), "{error}");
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
        assert!(error.contains("expected 23"), "{error}");
        assert!(error.contains("migrate-schema20.py"), "{error}");
        assert!(error.contains("migrate-schema21.py"), "{error}");
        assert!(!error.contains("migrate-schema19.py"), "{error}");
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
