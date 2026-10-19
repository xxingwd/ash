use ash_agent::AgentConfig;
use ash_core::{Entry, EntryId, ProjectId, SessionId, Turn, TurnStats};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Arc};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub directory: PathBuf,
    pub name: Option<String>,
    pub archived: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: SessionId,
    pub project_id: ProjectId,
    pub parent_id: Option<SessionId>,
    pub root_id: SessionId,
    pub name: String,
    pub title: Option<String>,
    pub config: AgentConfig,
    pub archived: bool,
    pub revision: u64,
    pub origin: Option<Origin>,
    pub created_at: String,
}
#[derive(Debug, Clone, Serialize)]
pub struct SessionView {
    #[serde(flatten)]
    pub session: Session,
    pub active_turn: Option<Turn>,
    pub last_turn: Option<Turn>,
    pub queued: usize,
    pub dispatch_enabled: bool,
    pub stopping: bool,
    pub usage: TurnStats,
}
/// Provenance only: a copy never shares mutable history with its source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub session_id: SessionId,
    pub point: Option<ForkPoint>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForkPoint {
    Before { entry_id: EntryId },
    Through { entry_id: EntryId },
}
#[derive(Debug, Clone, Serialize)]
pub struct EntryView {
    pub entry: Arc<Entry>,
}
impl EntryView {
    pub fn new(entry: Arc<Entry>) -> Self {
        Self { entry }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Scope {
    Projects,
    Project { project_id: ProjectId },
    Session { session_id: SessionId },
}
#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub scope: Scope,
    pub projects: Vec<Project>,
    pub sessions: Vec<SessionView>,
    pub entries: Vec<EntryView>,
    pub turns: Vec<Turn>,
    pub previews: Vec<Preview>,
}
#[derive(Debug, Clone, Serialize)]
pub struct Preview {
    pub session_id: SessionId,
    pub turn_id: ash_core::TurnId,
    pub entry_id: EntryId,
    pub text: String,
    pub thought: String,
    pub truncated: bool,
    pub tool: Option<serde_json::Value>,
}
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Change {
    Project { project: Project },
    Preferences { model: String },
    Session { view: Box<SessionView> },
    SessionDeleted { session_id: SessionId },
    Entry { view: EntryView },
    Turn { turn: Turn },
    Preview { preview: Preview },
}
