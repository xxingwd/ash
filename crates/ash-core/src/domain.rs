use crate::{Input, SessionId};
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
        let mut content = vec![crate::Content::Text(format!(
            "<agent_message session_id=\"{}\" message_id=\"{}\">",
            self.session_id, self.message_id
        ))];
        content.extend(self.input.content.iter().cloned());
        content.push(crate::Content::Text("</agent_message>".into()));
        Input { content }
    }
    pub fn display_text(&self) -> String {
        format!("Agent {}: {}", self.session_id, self.input.text())
    }
}
