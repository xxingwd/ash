use ash_agent::AgentConfig;
use ash_core::{
    BranchId, ItemId, ProjectId, SessionId, TurnCursor, TurnHead, TurnId, TurnResult, Usage,
};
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
    /// Fixed resource identity, separate from product ownership.
    pub workspace_id: ProjectId,
    pub active_turn_id: Option<TurnId>,
    /// Start of the active execution, unchanged by session or progress updates.
    pub active_started_at: Option<String>,
    pub last_result: Option<TurnResult>,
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
pub struct BranchView {
    pub id: BranchId,
    pub session_id: SessionId,
    pub fork: Option<TurnCursor>,
    pub head: Option<TurnHead>,
}
impl From<&ash_core::TurnBranch> for BranchView {
    fn from(branch: &ash_core::TurnBranch) -> Self {
        Self {
            id: branch.id,
            session_id: branch.session_id,
            fork: branch.fork,
            head: branch.head.clone(),
        }
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub scope: Scope,
    pub projects: Vec<Project>,
    pub sessions: Vec<SessionView>,
    pub branches: Vec<BranchView>,
    pub turns: Vec<Arc<crate::TurnView>>,
    pub items: Vec<crate::ItemOverview>,
    pub history: Option<crate::TurnHistoryRange>,
    pub queue_next: Option<ash_core::QueueOrder>,
    pub queue_range_id: Option<String>,
}
/// A root session and the revision captured when the batch was selected.
#[derive(Debug, Clone, Copy)]
pub struct SessionArchiveTarget {
    pub session_id: SessionId,
    pub expected_revision: u64,
}

/// The committed metadata delta for one session in an archive batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ArchivedSession {
    pub session_id: SessionId,
    pub revision: u64,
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
    SessionsArchived {
        sessions: Vec<ArchivedSession>,
    },
    SessionDeleted {
        session_id: SessionId,
    },
    Branch {
        branch: BranchView,
    },
    TurnBaseline {
        range_id: String,
        turn: Arc<crate::TurnView>,
    },
    ItemBaseline {
        range_id: String,
        item: crate::ItemOverview,
    },
    QueueChanged {
        session_id: SessionId,
    },
    TurnUpdate {
        update: crate::TurnUpdate,
    },
    TimelineChanged {
        session_id: SessionId,
        turn_id: TurnId,
    },
    ItemUpdate {
        update: crate::ItemUpdate,
    },
    ItemDetailUpdate {
        session_id: SessionId,
        turn_id: TurnId,
        item_id: ItemId,
        operation: crate::ItemDetailOperation,
    },
    ItemsRemoved {
        session_id: SessionId,
        turn_id: TurnId,
        item_ids: Vec<ItemId>,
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
        after: Option<TurnCursor>,
    },
    Regenerate {
        branch_id: BranchId,
        turn_id: TurnId,
        input_item_id: ItemId,
    },
    Edit {
        branch_id: BranchId,
        item_id: ItemId,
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
