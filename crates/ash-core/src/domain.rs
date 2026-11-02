use crate::{Content, MessageRef, MessageResult};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct QueueOrder(pub u64);

/// Whether a pending input can authorize a new execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    Active,
    Passive,
}

/// Trusted authorship. References describe provenance, never control permissions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InputOrigin {
    User,
    Agent {
        source: MessageRef,
    },
    AgentFinished {
        execution: MessageRef,
        result: MessageResult,
    },
    RequestCancelled {
        request: MessageRef,
    },
}
impl InputOrigin {
    pub fn source(&self) -> Option<&MessageRef> {
        match self {
            Self::User => None,
            Self::Agent { source } => Some(source),
            Self::AgentFinished { execution, .. } => Some(execution),
            Self::RequestCancelled { request } => Some(request),
        }
    }
    pub fn source_mut(&mut self) -> Option<&mut MessageRef> {
        match self {
            Self::User => None,
            Self::Agent { source } => Some(source),
            Self::AgentFinished { execution, .. } => Some(execution),
            Self::RequestCancelled { request } => Some(request),
        }
    }
    pub fn model_content(&self, content: Vec<Content>) -> Vec<Content> {
        let Some(source) = self.source() else {
            return content;
        };
        let (tag, detail) = match self {
            Self::User => return content,
            Self::Agent { .. } => ("agent_message", String::new()),
            Self::AgentFinished { result, .. } => (
                "agent_finished",
                format!(" status='{}'", crate::escape_xml(&format!("{result:?}"))),
            ),
            Self::RequestCancelled { .. } => ("request_cancelled", String::new()),
        };
        std::iter::once(Content::Text(format!(
            "<{tag} session_id=\"{}\" message_id=\"{}\"{detail}>",
            source.session_id, source.message_id
        )))
        .chain(content)
        .chain(std::iter::once(Content::Text(format!("</{tag}>"))))
        .collect()
    }
}
