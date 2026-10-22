use crate::{Content, Input, SessionId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct QueueOrder(pub u64);

/// Immutable input projection embedded in one confirmed tool result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceivedInput {
    pub message_id: crate::MessageId,
    pub session_id: SessionId,
    pub input: Input,
}
impl ReceivedInput {
    pub fn model_input(&self) -> Input {
        Input {
            content: wrap_agent_message(
                self.input.content.clone(),
                self.session_id,
                self.message_id,
            ),
        }
    }
}

/// Wrap content in the model-visible agent envelope. Callers supply the ids that
/// belong to their own fact: a received input uses its local ids, while a sourced
/// user message uses the origin ids.
pub fn wrap_agent_message(
    mut content: Vec<Content>,
    session_id: impl std::fmt::Display,
    message_id: impl std::fmt::Display,
) -> Vec<Content> {
    content.insert(
        0,
        Content::Text(format!(
            "<agent_message session_id=\"{session_id}\" message_id=\"{message_id}\">"
        )),
    );
    content.push(Content::Text("</agent_message>".into()));
    content
}
