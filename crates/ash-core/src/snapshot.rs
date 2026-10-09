use std::sync::Arc;

use crate::{Conversation, SessionIdentity, SessionStats, TurnActivity, TurnId};

#[derive(Debug, Clone)]
pub struct SessionHistory {
    pub conversation: Conversation,
    pub snapshot: Arc<SessionSnapshot>,
    pub active: Option<ActiveTurn>,
}

#[derive(Debug, Clone)]
pub struct ActiveTurn {
    pub input: Arc<crate::AcceptedInput>,
    pub steps: Vec<Arc<crate::Step>>,
}

#[derive(Debug, Clone)]
pub struct SessionSnapshot {
    pub identity: SessionIdentity,
    pub title: Option<String>,
    pub stats: SessionStats,
    pub last_turn: Option<TurnId>,
    pub queued_turns: usize,
    pub current_input: Option<Arc<crate::AcceptedInput>>,
    pub queued_reports: std::collections::BTreeMap<String, usize>,
    pub last_result: Option<ExecutionStatus>,
    pub phase: SessionPhase,
    pub context: Option<ContextUsage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPhase {
    Idle,
    Running {
        turn_id: TurnId,
        activity: TurnActivity,
    },
    Cancelling {
        turn_id: TurnId,
        activity: TurnActivity,
    },
    Compacting,
    Closing,
    Closed,
}

impl SessionPhase {
    #[must_use]
    pub const fn current_turn(self) -> Option<(TurnId, TurnActivity)> {
        match self {
            Self::Running { turn_id, activity } | Self::Cancelling { turn_id, activity } => {
                Some((turn_id, activity))
            }
            Self::Idle | Self::Compacting | Self::Closing | Self::Closed => None,
        }
    }

    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(
            self,
            Self::Running { .. } | Self::Cancelling { .. } | Self::Compacting | Self::Closing
        )
    }
}

impl SessionSnapshot {
    #[must_use]
    pub fn total_activity(&self) -> TurnActivity {
        let current = self
            .phase
            .current_turn()
            .map(|(_, activity)| activity)
            .unwrap_or_default();
        TurnActivity {
            stats: self.stats.usage.saturating_add(current.stats),
            completed_tool_calls: self
                .stats
                .completed_tool_calls
                .saturating_add(current.completed_tool_calls),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextUsage {
    pub tokens: u64,
    pub limit: u64,
}

#[derive(Debug, Clone)]
pub struct SessionView {
    pub session: Arc<SessionSnapshot>,
    pub collaboration: Option<CollaborationView>,
}

#[derive(Debug, Clone)]
pub struct CollaborationView {
    pub lifecycle: CollaborationLifecycle,
    pub agents: Vec<ChildView>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CollaborationLifecycle {
    #[default]
    Open,
    Closing,
    Unavailable,
}

#[derive(Debug, Clone)]
pub struct ChildView {
    pub info: Arc<ChildInfo>,
    pub session: Option<Arc<SessionSnapshot>>,
}

#[derive(Debug, Clone)]
pub struct ChildInfo {
    pub identity: SessionIdentity,
    pub name: String,
    pub profile: String,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStatus {
    Yielded,
    Stopped,
    Failed,
    Cancelled,
    Truncated,
    Interrupted,
}

impl From<&crate::TurnResult> for ExecutionStatus {
    fn from(result: &crate::TurnResult) -> Self {
        match result {
            crate::TurnResult::Yielded => Self::Yielded,
            crate::TurnResult::Stopped(crate::StopReason::MaxTokens)
            | crate::TurnResult::Truncated => Self::Truncated,
            crate::TurnResult::Stopped(_) => Self::Stopped,
            crate::TurnResult::Failed(_) => Self::Failed,
            crate::TurnResult::Cancelled => Self::Cancelled,
            crate::TurnResult::Interrupted => Self::Interrupted,
        }
    }
}
