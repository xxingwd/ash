use ash_core::{SessionEvent, SessionId};

use crate::SubagentState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentEvent {
    pub parent_id: Option<SessionId>,
    pub root_id: SessionId,
    pub session_id: SessionId,
    pub name: String,
    pub kind: SubagentEventKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentEventKind {
    Snapshot {
        state: SubagentState,
        stats: ash_core::SessionStats,
        last_turn: Option<ash_core::TurnId>,
    },
    Session(SessionEvent),
    Removed,
}
