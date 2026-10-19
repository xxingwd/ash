use crate::{EntryId, Input, Item, SessionId, StopReason, ToolCallId, TurnId, TurnStats};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct QueueOrder(pub u64);
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HistorySeq(pub u64);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: EntryId,
    pub session_id: SessionId,
    pub created_at: String,
    pub discarded_at: Option<String>,
    pub body: EntryBody,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EntryBody {
    Input {
        source: InputSource,
        in_reply_to: Option<EntryId>,
        input: Input,
        queue_order: QueueOrder,
        processing: InputProcessing,
    },
    Output {
        turn_id: TurnId,
        history_seq: HistorySeq,
        items: Vec<Item>,
    },
    Summary {
        turn_id: TurnId,
        history_seq: HistorySeq,
        covered_through: HistorySeq,
        text: String,
    },
}
impl Entry {
    pub fn history_seq(&self) -> Option<HistorySeq> {
        match &self.body {
            EntryBody::Input {
                processing: InputProcessing::Turn { history_seq, .. },
                ..
            }
            | EntryBody::Output { history_seq, .. }
            | EntryBody::Summary { history_seq, .. } => Some(*history_seq),
            EntryBody::Input { .. } => None,
        }
    }
    pub fn turn_id(&self) -> Option<TurnId> {
        match &self.body {
            EntryBody::Input {
                processing: InputProcessing::Turn { turn_id, .. },
                ..
            }
            | EntryBody::Output { turn_id, .. }
            | EntryBody::Summary { turn_id, .. } => Some(*turn_id),
            EntryBody::Input { .. } => None,
        }
    }
    pub fn is_pending(&self) -> bool {
        self.discarded_at.is_none()
            && matches!(
                self.body,
                EntryBody::Input {
                    processing: InputProcessing::Pending,
                    ..
                }
            )
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InputSource {
    User,
    Agent {
        turn_id: TurnId,
        entry_id: EntryId,
        tool_call_id: ToolCallId,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InputProcessing {
    Pending,
    Turn {
        turn_id: TurnId,
        history_seq: HistorySeq,
    },
    ConsumedBy {
        entry_id: EntryId,
        tool_call_id: ToolCallId,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnKind {
    Input,
    Compaction,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum TurnResult {
    Yielded,
    Stopped(StopReason),
    Cancelled,
    Interrupted,
    Truncated,
    Failed(String),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    pub id: TurnId,
    pub session_id: SessionId,
    pub kind: TurnKind,
    pub started_at: String,
    pub result: Option<TurnResult>,
    pub confirmed_usage: TurnStats,
}
/// Immutable input projection embedded in one confirmed tool result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceivedInput {
    pub entry_id: EntryId,
    pub session_id: SessionId,
    pub input: Input,
}
impl ReceivedInput {
    pub fn model_input(&self) -> Input {
        let mut content = vec![crate::Content::Text(format!(
            "<agent_message session_id=\"{}\" entry_id=\"{}\">",
            self.session_id, self.entry_id
        ))];
        content.extend(self.input.content.iter().cloned());
        content.push(crate::Content::Text("</agent_message>".into()));
        Input { content }
    }
    pub fn display_text(&self) -> String {
        format!("Agent {}: {}", self.session_id, self.input.text())
    }
}
