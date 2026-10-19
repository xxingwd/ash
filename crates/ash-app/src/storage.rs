// The new schema is exercised independently until the Runtime/DTO atomic cutover.
#[cfg(test)]
mod messages;

use crate::{ForkPoint, Origin, Project, Session};
use ash_core::{
    AppError, AshError, Entry, EntryBody, EntryId, HistorySeq, Input, InputProcessing, InputSource,
    ProjectId, QueueOrder, SessionId, ToolCallId, Turn, TurnId, TurnKind, TurnResult, TurnStats,
};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{de::DeserializeOwned, Serialize};
use std::{fs::OpenOptions, path::Path, sync::Arc, thread};
use tokio::sync::{mpsc, oneshot};

pub(crate) type Result<T> = std::result::Result<T, AshError>;
const SCHEMA: &str = r#"
BEGIN IMMEDIATE;
CREATE TABLE projects (
    id TEXT PRIMARY KEY,
    directory TEXT NOT NULL UNIQUE,
    name TEXT,
    archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN (0,1))
);
CREATE TABLE preferences (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    parent_id TEXT REFERENCES sessions(id),
    root_id TEXT NOT NULL REFERENCES sessions(id) DEFERRABLE INITIALLY DEFERRED,
    name TEXT NOT NULL,
    title TEXT,
    config TEXT NOT NULL,
    archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN (0,1)),
    revision INTEGER NOT NULL DEFAULT 0,
    origin TEXT,
    next_queue INTEGER NOT NULL DEFAULT 1,
    next_history INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    CHECK((parent_id IS NULL AND id=root_id)
       OR (parent_id IS NOT NULL AND id!=root_id AND id!=parent_id))
);
CREATE INDEX sessions_project ON sessions(project_id,id);
CREATE INDEX sessions_root ON sessions(root_id,id);
CREATE TABLE turns (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    kind TEXT NOT NULL CHECK(kind IN ('input','compaction')),
    started_at TEXT NOT NULL,
    result TEXT,
    usage TEXT NOT NULL,
    UNIQUE(id,session_id)
);
CREATE UNIQUE INDEX one_active_turn ON turns(session_id) WHERE result IS NULL;
"#;
const ENTRY_TABLE: &str = r#"
CREATE TABLE entries (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    kind TEXT NOT NULL CHECK(kind IN ('input','output','summary')),
    payload TEXT NOT NULL,
    created_at TEXT NOT NULL,
    discarded_at TEXT,
    queue_order INTEGER,
    history_seq INTEGER,
    turn_id TEXT,
    consumed_by TEXT,
    consumed_call_id TEXT,
    source_turn_id TEXT,
    source_entry_id TEXT,
    source_call_id TEXT,
    in_reply_to TEXT,
    covered_through INTEGER,
    UNIQUE(id,session_id),
    UNIQUE(session_id,queue_order),
    UNIQUE(session_id,history_seq),
    FOREIGN KEY(turn_id,session_id) REFERENCES turns(id,session_id),
    FOREIGN KEY(consumed_by,session_id) REFERENCES entries(id,session_id)
        DEFERRABLE INITIALLY DEFERRED,
    CHECK((source_turn_id IS NULL AND source_entry_id IS NULL AND source_call_id IS NULL)
       OR (source_turn_id IS NOT NULL AND source_entry_id IS NOT NULL AND source_call_id IS NOT NULL)),
    CHECK((consumed_by IS NULL)=(consumed_call_id IS NULL)),
    CHECK(
        (kind='input' AND queue_order IS NOT NULL AND covered_through IS NULL
            AND ((turn_id IS NULL AND history_seq IS NULL)
              OR (turn_id IS NOT NULL AND history_seq IS NOT NULL AND consumed_by IS NULL)))
        OR (kind='output' AND queue_order IS NULL AND turn_id IS NOT NULL
            AND history_seq IS NOT NULL AND consumed_by IS NULL AND source_turn_id IS NULL
            AND in_reply_to IS NULL AND covered_through IS NULL)
        OR (kind='summary' AND queue_order IS NULL AND turn_id IS NOT NULL
            AND history_seq IS NOT NULL AND consumed_by IS NULL AND source_turn_id IS NULL
            AND in_reply_to IS NULL AND covered_through IS NOT NULL AND covered_through<history_seq)
    )
);
"#;
const ENTRY_INDEXES: &str = r#"
CREATE UNIQUE INDEX one_trigger ON entries(turn_id) WHERE kind='input' AND turn_id IS NOT NULL;
CREATE INDEX pending_inputs ON entries(session_id,queue_order)
    WHERE kind='input' AND turn_id IS NULL AND consumed_by IS NULL AND discarded_at IS NULL;
CREATE INDEX entries_history ON entries(session_id,history_seq)
    WHERE history_seq IS NOT NULL AND discarded_at IS NULL;
CREATE INDEX entries_source ON entries(source_turn_id,queue_order) WHERE source_turn_id IS NOT NULL;
"#;

// Historical communication identities remain provenance after their source is deleted.
fn migrate_sessions(connection: &mut Connection) -> Result<()> {
    let tx = connection.transaction().map_err(db)?;
    tx.execute_batch("UPDATE sessions SET archived=1 WHERE discarded=1; ALTER TABLE sessions DROP COLUMN discarded;").map_err(db)?;
    tx.execute_batch(&ENTRY_TABLE.replace("CREATE TABLE entries", "CREATE TABLE entries_new"))
        .map_err(db)?;
    tx.execute_batch("INSERT INTO entries_new SELECT * FROM entries; DROP TABLE entries; ALTER TABLE entries_new RENAME TO entries;").map_err(db)?;
    tx.execute_batch(ENTRY_INDEXES).map_err(db)?;
    tx.execute_batch("PRAGMA user_version=3;").map_err(db)?;
    tx.commit().map_err(db)
}

fn db(error: impl std::fmt::Display) -> AshError {
    AshError::Storage(error.to_string())
}
pub(crate) fn now() -> String {
    chrono::Utc::now().to_rfc3339()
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
    })
}
fn turn(row: &Row<'_>) -> rusqlite::Result<Turn> {
    Ok(Turn {
        id: id(row, "id")?,
        session_id: id(row, "session_id")?,
        kind: match row.get::<_, String>("kind")?.as_str() {
            "input" => TurnKind::Input,
            _ => TurnKind::Compaction,
        },
        started_at: row.get("started_at")?,
        result: row
            .get::<_, Option<String>>("result")?
            .map(decode)
            .transpose()?,
        confirmed_usage: decode(row.get("usage")?)?,
    })
}
fn entry(row: &Row<'_>) -> rusqlite::Result<Entry> {
    let kind: String = row.get("kind")?;
    let body = match kind.as_str() {
        "input" => {
            let source = match optional_id(row, "source_turn_id")? {
                Some(turn_id) => InputSource::Agent {
                    turn_id,
                    entry_id: id(row, "source_entry_id")?,
                    tool_call_id: ToolCallId::from_provider(
                        row.get::<_, String>("source_call_id")?,
                    ),
                },
                None => InputSource::User,
            };
            let processing = if let Some(turn_id) = optional_id(row, "turn_id")? {
                InputProcessing::Turn {
                    turn_id,
                    history_seq: HistorySeq(natural(row, "history_seq")?),
                }
            } else if let Some(entry_id) = optional_id(row, "consumed_by")? {
                InputProcessing::ConsumedBy {
                    entry_id,
                    tool_call_id: ToolCallId::from_provider(
                        row.get::<_, String>("consumed_call_id")?,
                    ),
                }
            } else {
                InputProcessing::Pending
            };
            EntryBody::Input {
                source,
                in_reply_to: optional_id(row, "in_reply_to")?,
                input: decode(row.get("payload")?)?,
                queue_order: QueueOrder(natural(row, "queue_order")?),
                processing,
            }
        }
        "output" => EntryBody::Output {
            turn_id: id(row, "turn_id")?,
            history_seq: HistorySeq(natural(row, "history_seq")?),
            items: decode(row.get("payload")?)?,
        },
        _ => EntryBody::Summary {
            turn_id: id(row, "turn_id")?,
            history_seq: HistorySeq(natural(row, "history_seq")?),
            covered_through: HistorySeq(natural(row, "covered_through")?),
            text: decode(row.get("payload")?)?,
        },
    };
    Ok(Entry {
        id: id(row, "id")?,
        session_id: id(row, "session_id")?,
        created_at: row.get("created_at")?,
        discarded_at: row.get("discarded_at")?,
        body,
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
#[derive(Clone)]
pub(crate) struct Store {
    sender: mpsc::Sender<Job>,
}
impl Store {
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
                        if count != 0 {
                            return Err(db("unrecognized database schema"));
                        }
                        connection.execute_batch(&[SCHEMA, ENTRY_TABLE, ENTRY_INDEXES, "PRAGMA user_version=3; COMMIT;"].concat()).map_err(db)?;
                    } else if version == 2 {
                        migrate_sessions(&mut connection)?;
                    } else if version != 3 {
                        return Err(db(format!("unsupported schema version {version}; expected 3 (start with a new --data-dir)")));
                    }
                    connection.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;").map_err(db)?;
                    let tx = connection.transaction().map_err(db)?;
                    tx.execute("UPDATE sessions SET revision=revision+1 WHERE id IN (SELECT session_id FROM turns WHERE result IS NULL)", []).map_err(db)?;
                    tx.execute("UPDATE turns SET result=?1 WHERE result IS NULL", [encode(&TurnResult::Interrupted)?]).map_err(db)?;
                    tx.commit().map_err(db)?;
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
        self.call(|c| query(c, "SELECT * FROM projects ORDER BY directory", [], project))
            .await
    }
    pub async fn register_project(
        &self,
        directory: std::path::PathBuf,
        name: Option<String>,
    ) -> Result<Project> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            tx.execute("INSERT INTO projects(id,directory,name) VALUES(?1,?2,?3) ON CONFLICT(directory) DO UPDATE SET archived=0,name=coalesce(excluded.name,projects.name)", params![ProjectId::new().to_string(), directory.to_string_lossy(), name]).map_err(db)?;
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
                Ok(existing) => return if existing.project_id == value.project_id && existing.parent_id == value.parent_id && existing.root_id == value.root_id && existing.origin == value.origin && existing.config == value.config { Ok(()) } else { Err(AppError::Conflict.into()) },
                Err(AshError::App(AppError::NotFound)) => {}
                Err(error) => return Err(error),
            }
            let tx = c.transaction().map_err(db)?;
            get_project(&tx, value.project_id)?;
            if let Some(parent) = value.parent_id {
                let parent = get_session(&tx, parent)?;
                if parent.parent_id.is_some() || parent.root_id != value.root_id || parent.project_id != value.project_id {
                    return Err(AppError::Forbidden.into());
                }
            } else if value.root_id != value.id {
                return Err(AppError::Conflict.into());
            }
            tx.execute("INSERT INTO sessions(id,project_id,parent_id,root_id,name,config,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7)", params![value.id.to_string(), value.project_id.to_string(), value.parent_id.map(|v| v.to_string()), value.root_id.to_string(), value.name, encode(&value.config)?, value.created_at]).map_err(db)?;
            tx.commit().map_err(db)?;
            Ok(())
        })
        .await
    }
    pub async fn entry(&self, id: EntryId) -> Result<Arc<Entry>> {
        self.call(move |c| get_entry(c, id).map(Arc::new)).await
    }
    pub async fn turn(&self, id: TurnId) -> Result<Turn> {
        self.call(move |c| get_turn(c, id)).await
    }
    pub async fn turns(&self, session_id: SessionId) -> Result<Vec<Turn>> {
        self.call(move |c| {
            query(
                c,
                "SELECT * FROM turns WHERE session_id=?1 ORDER BY rowid DESC",
                [session_id.to_string()],
                turn,
            )
        })
        .await
    }
    pub async fn context_entries(&self, session_id: SessionId) -> Result<Vec<Arc<Entry>>> {
        self.call(move |c| {
            let summary = c.query_row("SELECT * FROM entries WHERE session_id=?1 AND kind='summary' AND discarded_at IS NULL ORDER BY history_seq DESC LIMIT 1", [session_id.to_string()], entry).optional().map_err(db)?;
            let covered = summary.as_ref().and_then(|e| if let EntryBody::Summary { covered_through, .. } = e.body { Some(covered_through.0) } else { None }).unwrap_or(0);
            let bytes: i64 = c.query_row("SELECT coalesce(sum(length(payload)),0) FROM entries WHERE session_id=?1 AND history_seq>?2 AND kind!='summary' AND discarded_at IS NULL", params![session_id.to_string(), integer(covered)?], |r| r.get(0)).map_err(db)?;
            if bytes > 8 * 1024 * 1024 {
                return Err(AppError::PayloadTooLarge.into());
            }
            let suffix = query(c, "SELECT * FROM entries WHERE session_id=?1 AND history_seq>?2 AND kind!='summary' AND discarded_at IS NULL ORDER BY history_seq", params![session_id.to_string(), integer(covered)?], entry)?;
            Ok(summary.into_iter().chain(suffix).map(Arc::new).collect())
        })
        .await
    }
    pub async fn pending_head(&self, session_id: SessionId) -> Result<Option<Arc<Entry>>> {
        self.call(move |c| c.query_row("SELECT * FROM entries WHERE session_id=?1 AND kind='input' AND turn_id IS NULL AND consumed_by IS NULL AND discarded_at IS NULL ORDER BY queue_order LIMIT 1", [session_id.to_string()], entry).optional().map(|v| v.map(Arc::new)).map_err(db)).await
    }
    pub async fn queued_count(&self, session_id: SessionId) -> Result<usize> {
        self.call(move |c| c.query_row("SELECT count(*) FROM entries WHERE session_id=?1 AND kind='input' AND turn_id IS NULL AND consumed_by IS NULL AND discarded_at IS NULL", [session_id.to_string()], |r| r.get::<_, i64>(0)).map(|v| v as usize).map_err(db)).await
    }
    pub async fn usage(&self, session_id: SessionId) -> Result<ash_core::TurnStats> {
        self.call(move |c| {
            let mut stmt = c
                .prepare("SELECT usage FROM turns WHERE session_id=?1")
                .map_err(db)?;
            let mut rows = stmt
                .query_map([session_id.to_string()], |r| {
                    decode::<ash_core::TurnStats>(r.get(0)?)
                })
                .map_err(db)?;
            rows.try_fold(ash_core::TurnStats::default(), |sum, row| {
                row.map(|v| sum.saturating_add(v))
            })
            .map_err(db)
        })
        .await
    }
    pub async fn last_turn(&self, session_id: SessionId) -> Result<Option<Turn>> {
        self.call(move |c| {
            c.query_row(
                "SELECT * FROM turns WHERE session_id=?1 ORDER BY rowid DESC LIMIT 1",
                [session_id.to_string()],
                turn,
            )
            .optional()
            .map_err(db)
        })
        .await
    }
    pub async fn wait_inputs(
        &self,
        session_id: SessionId,
        targets: Vec<SessionId>,
    ) -> Result<Vec<Arc<Entry>>> {
        self.call(move |c| {
            let mut stmt = c.prepare("SELECT e.* FROM entries e JOIN turns t ON e.source_turn_id=t.id WHERE e.session_id=?1 AND e.kind='input' AND e.turn_id IS NULL AND e.consumed_by IS NULL AND e.discarded_at IS NULL AND t.session_id IN(SELECT value FROM json_each(?2)) ORDER BY e.queue_order LIMIT 200").map_err(db)?;
            let mut rows = stmt.query(params![session_id.to_string(), encode(&targets)?]).map_err(db)?;
            let mut bytes = 0;
            let mut found = Vec::new();
            while let Some(row) = rows.next().map_err(db)? {
                let size = row.get::<_, String>("payload").map_err(db)?.len();
                if bytes + size > 256 * 1024 {
                    if found.is_empty() {
                        return Err(AppError::PayloadTooLarge.into());
                    }
                    break;
                }
                bytes += size;
                found.push(Arc::new(entry(row).map_err(db)?));
            }
            Ok(found)
        })
        .await
    }
    pub async fn send(
        &self,
        session_id: SessionId,
        entry_id: EntryId,
        input: Input,
        source: InputSource,
        in_reply_to: Option<EntryId>,
    ) -> Result<(Arc<Entry>, bool)> {
        self.call(move |c| {
            if let Some(existing) = optional_entry(c, entry_id)? {
                let same = existing.session_id == session_id
                    && matches!(&existing.body,EntryBody::Input{ input:stored,source:origin,in_reply_to:reply,..} if stored==&input && origin==&source && reply==&in_reply_to);
                return if same { Ok((Arc::new(existing), false)) } else { Err(AppError::Conflict.into()) };
            }
            let tx = c.transaction().map_err(db)?;
            get_session(&tx, session_id)?;
            let order: i64 = tx.query_row("SELECT next_queue FROM sessions WHERE id=?1", [session_id.to_string()], |r| r.get(0)).map_err(db)?;
            let (source_turn, source_entry, source_call) = match source {
                InputSource::User => (None, None, None),
                InputSource::Agent { turn_id, entry_id, tool_call_id } => (Some(turn_id.to_string()), Some(entry_id.to_string()), Some(tool_call_id.to_string())),
            };
            if let Some(reply) = in_reply_to {
                get_entry(&tx, reply)?;
            }
            tx.execute("INSERT INTO entries(id,session_id,kind,payload,created_at,queue_order,source_turn_id,source_entry_id,source_call_id,in_reply_to) VALUES(?1,?2,'input',?3,?4,?5,?6,?7,?8,?9)", params![entry_id.to_string(), session_id.to_string(), encode(&input)?, now(), order, source_turn, source_entry, source_call, in_reply_to.map(|v| v.to_string())]).map_err(db)?;
            tx.execute("UPDATE sessions SET next_queue=next_queue+1,revision=revision+1,title=coalesce(title,?2) WHERE id=?1", params![session_id.to_string(), input.title().map(|t| t.chars().take(100).collect::<String>())]).map_err(db)?;
            let result = get_entry(&tx, entry_id)?;
            tx.commit().map_err(db)?;
            Ok((Arc::new(result), true))
        })
        .await
    }
    pub async fn claim(&self, session_id: SessionId, input_id: Option<EntryId>) -> Result<Turn> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            get_session(&tx, session_id)?;
            let active: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM turns WHERE session_id=?1 AND result IS NULL)", [session_id.to_string()], |r| r.get(0)).map_err(db)?;
            if active {
                return Err(AppError::Busy.into());
            }
            if let Some(id) = input_id {
                let head: Option<String> = tx.query_row("SELECT id FROM entries WHERE session_id=?1 AND kind='input' AND turn_id IS NULL AND consumed_by IS NULL AND discarded_at IS NULL ORDER BY queue_order LIMIT 1", [session_id.to_string()], |r| r.get(0)).optional().map_err(db)?;
                if head.as_deref() != Some(id.to_string().as_str()) {
                    return Err(AppError::Conflict.into());
                }
            }
            let value = Turn { id: TurnId::new(), session_id, kind: if input_id.is_some() { TurnKind::Input } else { TurnKind::Compaction }, started_at: now(), result: None, confirmed_usage: TurnStats::default() };
            tx.execute("INSERT INTO turns(id,session_id,kind,started_at,usage) VALUES(?1,?2,?3,?4,?5)", params![value.id.to_string(), session_id.to_string(), if input_id.is_some() { "input" } else { "compaction" }, value.started_at, encode(&value.confirmed_usage)?]).map_err(db)?;
            if let Some(id) = input_id {
                let changed = tx.execute("UPDATE entries SET turn_id=?1,history_seq=(SELECT next_history FROM sessions WHERE id=?2) WHERE id=?3 AND session_id=?2 AND turn_id IS NULL AND consumed_by IS NULL AND discarded_at IS NULL", params![value.id.to_string(), session_id.to_string(), id.to_string()]).map_err(db)?;
                if changed != 1 {
                    return Err(AppError::Conflict.into());
                }
                tx.execute("UPDATE sessions SET next_history=next_history+1 WHERE id=?1", [session_id.to_string()]).map_err(db)?;
            }
            bump(&tx, session_id)?;
            tx.commit().map_err(db)?;
            Ok(value)
        })
        .await
    }
    pub async fn commit(
        &self,
        turn_id: TurnId,
        entry_id: EntryId,
        body: ash_agent::engine::Commit,
        usage: TurnStats,
        consumed: Vec<(EntryId, ToolCallId)>,
    ) -> Result<Arc<Entry>> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let running = get_turn(&tx, turn_id)?;
            if let Some(existing) = optional_entry(&tx, entry_id)? {
                let same = match (&body, &existing.body) {
                    (ash_agent::engine::Commit::Output { items }, EntryBody::Output { turn_id: owner, items: saved, .. }) => *owner == turn_id && saved == items,
                    (ash_agent::engine::Commit::Summary { text, covered_through }, EntryBody::Summary { turn_id: owner, text: saved, covered_through: end, .. }) => *owner == turn_id && saved == text && end == covered_through,
                    _ => false,
                };
                return if same { Ok(Arc::new(existing)) } else { Err(AppError::Conflict.into()) };
            }
            if running.result.is_some() {
                return Err(AppError::Conflict.into());
            }
            validate_usage(running.confirmed_usage, usage)?;
            let seq: i64 = tx.query_row("SELECT next_history FROM sessions WHERE id=?1", [running.session_id.to_string()], |r| r.get(0)).map_err(db)?;
            let (kind, payload, covered) = match body {
                ash_agent::engine::Commit::Output { items } => {
                    let calls = items.iter().filter_map(|item| if let ash_core::Item::ToolCall(call) = item { Some(call) } else { None }).collect::<Vec<_>>();
                    for (input_id, call_id) in &consumed {
                        let call = calls.iter().find(|call| &call.id == call_id).ok_or(AppError::Conflict)?;
                        let input = get_entry(&tx, *input_id)?;
                        if !input.is_pending() || input.session_id != running.session_id || !call.result.as_ref().is_ok_and(|v| v.messages.iter().any(|m| m.entry_id == *input_id)) {
                            return Err(AppError::Conflict.into());
                        }
                    }
                    for call in &calls {
                        if let Ok(output) = &call.result {
                            for message in &output.messages {
                                if !consumed.contains(&(message.entry_id, call.id.clone())) {
                                    return Err(AppError::Conflict.into());
                                }
                                let canonical = get_entry(&tx, message.entry_id)?;
                                let EntryBody::Input { input, source: InputSource::Agent { turn_id: sender, .. }, .. } = &canonical.body else {
                                    return Err(AppError::Conflict.into());
                                };
                                if input != &message.input || get_turn(&tx, *sender)?.session_id != message.session_id {
                                    return Err(AppError::Conflict.into());
                                }
                            }
                        }
                    }
                    ("output", encode(&items)?, None)
                }
                ash_agent::engine::Commit::Summary { text, covered_through } => {
                    if !consumed.is_empty() || integer(covered_through.0)? >= seq {
                        return Err(AppError::Conflict.into());
                    }
                    let overlaps: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM entries WHERE turn_id=?1 AND kind='input' AND history_seq<=?2)", params![turn_id.to_string(), integer(covered_through.0)?], |r| r.get(0)).map_err(db)?;
                    if overlaps {
                        return Err(AppError::Conflict.into());
                    }
                    ("summary", encode(&text)?, Some(integer(covered_through.0)?))
                }
            };
            tx.execute("INSERT INTO entries(id,session_id,kind,payload,created_at,history_seq,turn_id,covered_through) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)", params![entry_id.to_string(), running.session_id.to_string(), kind, payload, now(), seq, turn_id.to_string(), covered]).map_err(db)?;
            for (id, call) in consumed {
                tx.execute("UPDATE entries SET consumed_by=?1,consumed_call_id=?2 WHERE id=?3", params![entry_id.to_string(), call.to_string(), id.to_string()]).map_err(db)?;
            }
            tx.execute("UPDATE turns SET usage=?2, result=CASE WHEN kind='compaction' AND ?3='summary' THEN ?4 ELSE result END WHERE id=?1", params![turn_id.to_string(), encode(&usage)?, kind, encode(&TurnResult::Stopped(ash_core::StopReason::EndTurn))?]).map_err(db)?;
            tx.execute("UPDATE sessions SET next_history=next_history+1,revision=revision+1 WHERE id=?1", [running.session_id.to_string()]).map_err(db)?;
            let result = get_entry(&tx, entry_id)?;
            tx.commit().map_err(db)?;
            Ok(Arc::new(result))
        })
        .await
    }
    pub async fn finish(&self, id: TurnId, result: TurnResult, usage: TurnStats) -> Result<Turn> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let current = get_turn(&tx, id)?;
            if current.result.is_none() {
                validate_usage(current.confirmed_usage, usage)?;
                tx.execute(
                    "UPDATE turns SET result=?2,usage=?3 WHERE id=?1 AND result IS NULL",
                    params![id.to_string(), encode(&result)?, encode(&usage)?],
                )
                .map_err(db)?;
                bump(&tx, current.session_id)?;
            }
            let value = get_turn(&tx, id)?;
            tx.commit().map_err(db)?;
            Ok(value)
        })
        .await
    }
    pub async fn withdraw(&self, session_id: SessionId, id: EntryId) -> Result<Arc<Entry>> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let current = get_entry(&tx, id)?;
            if current.session_id != session_id {
                return Err(AppError::NotFound.into());
            }
            if !matches!(
                current.body,
                EntryBody::Input {
                    source: InputSource::User,
                    processing: InputProcessing::Pending,
                    ..
                }
            ) {
                return Err(AppError::Busy.into());
            }
            if current.discarded_at.is_none() {
                tx.execute(
                    "UPDATE entries SET discarded_at=?2 WHERE id=?1",
                    params![id.to_string(), now()],
                )
                .map_err(db)?;
                bump(&tx, session_id)?;
            }
            let value = get_entry(&tx, id)?;
            tx.commit().map_err(db)?;
            Ok(Arc::new(value))
        })
        .await
    }
    /// Copy one session atomically; repeated requests are identified by destination and origin.
    pub async fn copy_session(
        &self,
        source: SessionId,
        destination: SessionId,
        point: Option<ForkPoint>,
    ) -> Result<()> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let origin = Origin { session_id: source, point };
            match get_session(&tx, destination) {
                Ok(existing) => return if existing.origin.as_ref() == Some(&origin) { Ok(()) } else { Err(AppError::Conflict.into()) },
                Err(AshError::App(AppError::NotFound)) => {},
                Err(error) => return Err(error),
            }
            let source_session = get_session(&tx, source)?;
            let turns = query(&tx, "SELECT * FROM turns WHERE session_id=?1 ORDER BY rowid", [source.to_string()], turn)?;
            if turns.iter().any(|t| t.result.is_none()) { return Err(AppError::Busy.into()); }
            let entries = query(&tx, "SELECT * FROM entries WHERE session_id=?1 ORDER BY rowid", [source.to_string()], entry)?;
            let (turns, entries) = crate::copy::history(source, destination, turns, entries, point)?;
            tx.execute("INSERT INTO sessions(id,project_id,parent_id,root_id,name,title,config,origin,created_at,next_queue,next_history) VALUES(?1,?2,NULL,?1,?3,?4,?5,?6,?7,?8,?9)", params![destination.to_string(), source_session.project_id.to_string(), source_session.name, source_session.title, encode(&source_session.config)?, encode(&origin)?, now(), integer(entries.iter().filter_map(|e| match e.body { EntryBody::Input { queue_order, .. } => Some(queue_order.0), _ => None }).max().unwrap_or(0)+1)?, integer(entries.iter().filter_map(|e| e.history_seq().map(|v|v.0)).max().unwrap_or(0)+1)?]).map_err(db)?;
            for t in turns {
                tx.execute("INSERT INTO turns(id,session_id,kind,started_at,result,usage) VALUES(?1,?2,?3,?4,?5,?6)", params![t.id.to_string(), destination.to_string(), if t.kind==TurnKind::Input {"input"} else {"compaction"}, t.started_at, t.result.as_ref().map(encode).transpose()?, encode(&t.confirmed_usage)?]).map_err(db)?;
            }
            // Reply references can point forward in insertion order.
            tx.execute_batch("PRAGMA defer_foreign_keys=ON").map_err(db)?;
            for e in entries { insert_entry(&tx, e)?; }
            tx.commit().map_err(db)
        }).await
    }
    pub async fn entries(&self, session_id: SessionId) -> Result<Vec<Arc<Entry>>> {
        self.call(move |c| {
            get_session(c, session_id)?;
            Ok(query(
                c,
                "SELECT * FROM entries WHERE session_id=?1 ORDER BY rowid",
                [session_id.to_string()],
                entry,
            )?
            .into_iter()
            .map(Arc::new)
            .collect())
        })
        .await
    }
    pub async fn communications(&self, root_id: SessionId) -> Result<Vec<Arc<Entry>>> {
        self.call(move |c| Ok(query(c, "SELECT e.* FROM entries e JOIN sessions s ON s.id=e.session_id WHERE s.root_id=?1 AND e.source_turn_id IS NOT NULL ORDER BY e.rowid", [root_id.to_string()], entry)?.into_iter().map(Arc::new).collect())).await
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
    pub async fn update_session(&self, value: Session, expected: u64) -> Result<()> {
        self.call(move |c| {
            let changed = c.execute("UPDATE sessions SET config=?2,archived=?3,title=?4,revision=revision+1 WHERE id=?1 AND revision=?5", params![value.id.to_string(), encode(&value.config)?, value.archived, value.title, integer(expected)?]).map_err(db)?;
            if changed == 1 {
                Ok(())
            } else {
                Err(AppError::Conflict.into())
            }
        })
        .await
    }
    pub async fn delete_session(&self, id: SessionId) -> Result<Vec<Session>> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            tx.execute_batch("PRAGMA defer_foreign_keys=ON;").map_err(db)?;
            get_session(&tx, id)?;
            let deleted = query(&tx, "SELECT * FROM sessions WHERE id=?1 OR root_id=?1", [id.to_string()], session)?;
            tx.execute("DELETE FROM entries WHERE session_id IN (SELECT id FROM sessions WHERE id=?1 OR root_id=?1)", [id.to_string()]).map_err(db)?;
            tx.execute("DELETE FROM turns WHERE session_id IN (SELECT id FROM sessions WHERE id=?1 OR root_id=?1)", [id.to_string()]).map_err(db)?;
            tx.execute("DELETE FROM sessions WHERE id=?1 OR root_id=?1", [id.to_string()]).map_err(db)?;
            tx.commit().map_err(db)?;
            Ok(deleted)
        }).await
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
fn validate_usage(previous: TurnStats, next: TurnStats) -> Result<()> {
    if next.input_tokens < previous.input_tokens
        || next.output_tokens < previous.output_tokens
        || next.generation_ms < previous.generation_ms
    {
        return Err(AppError::Conflict.into());
    }
    Ok(())
}
fn bump(c: &Connection, id: SessionId) -> Result<()> {
    c.execute(
        "UPDATE sessions SET revision=revision+1 WHERE id=?1",
        [id.to_string()],
    )
    .map(|_| ())
    .map_err(db)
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
fn get_entry(c: &Connection, id: EntryId) -> Result<Entry> {
    c.query_row("SELECT * FROM entries WHERE id=?1", [id.to_string()], entry)
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound.into())
}
fn get_turn(c: &Connection, id: TurnId) -> Result<Turn> {
    c.query_row("SELECT * FROM turns WHERE id=?1", [id.to_string()], turn)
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

fn optional_entry(c: &Connection, id: EntryId) -> Result<Option<Entry>> {
    c.query_row("SELECT * FROM entries WHERE id=?1", [id.to_string()], entry)
        .optional()
        .map_err(db)
}

fn insert_entry(c: &Connection, e: Entry) -> Result<()> {
    let (
        kind,
        payload,
        queue,
        seq,
        turn,
        consumed,
        call,
        source_turn,
        source_entry,
        source_call,
        reply,
        covered,
    ) = match e.body {
        EntryBody::Input {
            source,
            in_reply_to,
            input,
            queue_order,
            processing,
        } => {
            let (turn, seq, consumed, call) = match processing {
                InputProcessing::Pending => (None, None, None, None),
                InputProcessing::Turn {
                    turn_id,
                    history_seq,
                } => (
                    Some(turn_id.to_string()),
                    Some(integer(history_seq.0)?),
                    None,
                    None,
                ),
                InputProcessing::ConsumedBy {
                    entry_id,
                    tool_call_id,
                } => (
                    None,
                    None,
                    Some(entry_id.to_string()),
                    Some(tool_call_id.to_string()),
                ),
            };
            let (st, se, sc) = match source {
                InputSource::User => (None, None, None),
                InputSource::Agent {
                    turn_id,
                    entry_id,
                    tool_call_id,
                } => (
                    Some(turn_id.to_string()),
                    Some(entry_id.to_string()),
                    Some(tool_call_id.to_string()),
                ),
            };
            (
                "input",
                encode(&input)?,
                Some(integer(queue_order.0)?),
                seq,
                turn,
                consumed,
                call,
                st,
                se,
                sc,
                in_reply_to.map(|v| v.to_string()),
                None,
            )
        }
        EntryBody::Output {
            turn_id,
            history_seq,
            items,
        } => (
            "output",
            encode(&items)?,
            None,
            Some(integer(history_seq.0)?),
            Some(turn_id.to_string()),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ),
        EntryBody::Summary {
            turn_id,
            history_seq,
            covered_through,
            text,
        } => (
            "summary",
            encode(&text)?,
            None,
            Some(integer(history_seq.0)?),
            Some(turn_id.to_string()),
            None,
            None,
            None,
            None,
            None,
            None,
            Some(integer(covered_through.0)?),
        ),
    };
    c.execute("INSERT INTO entries(id,session_id,kind,payload,created_at,discarded_at,queue_order,history_seq,turn_id,consumed_by,consumed_call_id,source_turn_id,source_entry_id,source_call_id,in_reply_to,covered_through) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)", params![e.id.to_string(),e.session_id.to_string(),kind,payload,e.created_at,e.discarded_at,queue,seq,turn,consumed,call,source_turn,source_entry,source_call,reply,covered]).map_err(db)?;
    Ok(())
}
