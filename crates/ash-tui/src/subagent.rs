use ash_core::{SessionEvent, SessionId, TurnActivity, TurnId};

/// Presentation-only snapshot of a child agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentView {
    pub root_id: SessionId,
    pub session_id: SessionId,
    pub name: String,
    pub state: SubagentViewState,
    pub activity: TurnActivity,
    pub completed_activity: TurnActivity,
    pub active_turn: Option<TurnId>,
}

impl SubagentView {
    /// UI totals: settled turns plus the current turn's replaceable snapshot.
    pub fn total_activity(&self) -> TurnActivity {
        TurnActivity {
            stats: self
                .completed_activity
                .stats
                .saturating_add(self.activity.stats),
            completed_tool_calls: self
                .completed_activity
                .completed_tool_calls
                .saturating_add(self.activity.completed_tool_calls),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentUpdate {
    pub root_id: SessionId,
    pub session_id: SessionId,
    pub name: String,
    pub kind: SubagentUpdateKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentUpdateKind {
    Snapshot {
        state: SubagentViewState,
        stats: ash_core::SessionStats,
        last_turn: Option<TurnId>,
    },
    Session(SessionEvent),
    Removed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentViewState {
    Idle,
    Running,
}

impl SubagentViewState {
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Running)
    }
}
