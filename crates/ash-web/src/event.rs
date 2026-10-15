use std::sync::Arc;

use ash_core::{SessionEvent, SessionInput, Step, ToolCallId, Turn, TurnActivity, TurnId};
use serde::Serialize;

/// Transport events keep structured inputs and committed steps intact for replay.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum EventResponse {
    Started {
        turn_id: TurnId,
        input: Arc<SessionInput>,
    },
    Retrying {
        turn_id: TurnId,
    },
    Text {
        turn_id: TurnId,
        text: String,
    },
    Thought {
        turn_id: TurnId,
        text: String,
    },
    Activity {
        turn_id: TurnId,
        activity: TurnActivity,
    },
    Context {
        turn_id: TurnId,
        tokens: u64,
        limit: u64,
    },
    ToolStarted {
        turn_id: TurnId,
        id: ToolCallId,
        name: String,
        arguments: serde_json::Value,
    },
    ToolFinished {
        turn_id: TurnId,
        id: ToolCallId,
        result: Result<String, String>,
    },
    StepCommitted {
        turn_id: TurnId,
        index: usize,
        step: Arc<Step>,
    },
    Finished {
        turn: Arc<Turn>,
        summary: Option<String>,
    },
    Discarded {
        turn_id: TurnId,
        error: Option<String>,
    },
}

impl From<SessionEvent> for EventResponse {
    fn from(event: SessionEvent) -> Self {
        match event {
            SessionEvent::Started { turn_id, input } => Self::Started { turn_id, input },
            SessionEvent::Retrying { turn_id } => Self::Retrying { turn_id },
            SessionEvent::Text { turn_id, text } => Self::Text { turn_id, text },
            SessionEvent::Thought { turn_id, text } => Self::Thought { turn_id, text },
            SessionEvent::Activity { turn_id, activity } => Self::Activity { turn_id, activity },
            SessionEvent::Context {
                turn_id,
                tokens,
                limit,
            } => Self::Context {
                turn_id,
                tokens,
                limit,
            },
            SessionEvent::ToolStarted {
                turn_id,
                id,
                name,
                arguments,
            } => Self::ToolStarted {
                turn_id,
                id,
                name,
                arguments,
            },
            SessionEvent::ToolFinished {
                turn_id,
                id,
                result,
            } => Self::ToolFinished {
                turn_id,
                id,
                result,
            },
            SessionEvent::StepCommitted {
                turn_id,
                index,
                step,
            } => Self::StepCommitted {
                turn_id,
                index,
                step,
            },
            SessionEvent::Finished { turn, summary } => Self::Finished { turn, summary },
            SessionEvent::Discarded { turn_id, error } => Self::Discarded { turn_id, error },
        }
    }
}
