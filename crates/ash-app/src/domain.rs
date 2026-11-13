use ash_agent::AgentConfig;
use ash_core::{Branch, BranchId, MessageId, MessageResult, ProjectId, SessionId, Usage};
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
    pub selected_branch_id: BranchId,
    pub name: String,
    pub title: Option<String>,
    pub config: AgentConfig,
    pub archived: bool,
    pub revision: u64,
    pub origin: Option<Origin>,
    pub created_at: String,
    /// Maximum creation or Followup/Steer submission time; never moves backwards.
    /// Reads, metadata edits, Inject submissions and execution completion do not change it.
    pub updated_at: String,
}
#[derive(Debug, Clone, Serialize)]
pub struct SessionView {
    #[serde(flatten)]
    pub session: Session,
    pub active_message_id: Option<MessageId>,
    /// Start of the active execution, unchanged by session or progress updates.
    pub active_started_at: Option<String>,
    pub last_result: Option<MessageResult>,
    pub queued: usize,
    pub dispatch_enabled: bool,
    /// Persistent Bot enablement; `None` for ordinary sessions.
    pub bot_enabled: Option<bool>,
    pub stopping: bool,
    pub usage: Usage,
    pub current_step: Option<crate::StepPreview>,
}
/// Provenance only: a copy owns all its records independently.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub session_id: SessionId,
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
    pub branches: Vec<Branch>,
    pub messages: Vec<Arc<crate::MessageView>>,
    pub history: Option<crate::HistoryRange>,
    pub queue_next: Option<ash_core::QueueOrder>,
    pub queue_range_id: Option<String>,
    pub communications: crate::CommunicationPage,
}
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Change {
    Project {
        project: Project,
    },
    Session {
        view: Box<SessionView>,
    },
    SessionDeleted {
        session_id: SessionId,
    },
    Branch {
        branch: Branch,
    },
    MessageBaseline {
        range_id: String,
        message: Arc<crate::MessageView>,
    },
    Communication {
        preview: crate::CommunicationPreview,
    },
    QueueChanged {
        session_id: SessionId,
    },
    MessageUpdate {
        update: crate::MessageUpdate,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BranchPreparation {
    Replay,
    Apply,
}

#[derive(Debug, Clone)]
pub(crate) enum BranchAction {
    Fork {
        branch_id: BranchId,
        after: Option<MessageId>,
    },
    Regenerate {
        branch_id: BranchId,
        assistant: MessageId,
        input: MessageId,
    },
    Edit {
        branch_id: BranchId,
        user: MessageId,
    },
    Select {
        branch_id: BranchId,
    },
}
impl BranchAction {
    pub fn branch_id(&self) -> BranchId {
        match self {
            Self::Fork { branch_id, .. }
            | Self::Regenerate { branch_id, .. }
            | Self::Edit { branch_id, .. }
            | Self::Select { branch_id } => *branch_id,
        }
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct BranchChange {
    pub snapshot: Snapshot,
    pub draft: Option<ash_core::Input>,
}
