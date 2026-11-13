use crate::{Content, MessageRef, MessageResult};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct QueueOrder(pub u64);

/// Controls whether an input starts or joins an execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    Followup,
    Steer,
    Inject,
}

/// Trusted authorship. References describe provenance, never control permissions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InputOrigin {
    User,
    Channel {
        channel_id: String,
        sender: String,
    },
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
            Self::User | Self::Channel { .. } => None,
            Self::Agent { source } => Some(source),
            Self::AgentFinished { execution, .. } => Some(execution),
            Self::RequestCancelled { request } => Some(request),
        }
    }
    pub fn source_mut(&mut self) -> Option<&mut MessageRef> {
        match self {
            Self::User | Self::Channel { .. } => None,
            Self::Agent { source } => Some(source),
            Self::AgentFinished { execution, .. } => Some(execution),
            Self::RequestCancelled { request } => Some(request),
        }
    }
    pub fn model_content(&self, content: Vec<Content>) -> Vec<Content> {
        let (tag, source, detail) = match self {
            Self::User => return content,
            Self::Channel { channel_id, sender } => {
                return std::iter::once(Content::Text(format!(
                    "<channel_message channel=\"{}\" sender=\"{}\">",
                    crate::escape_xml(channel_id),
                    crate::escape_xml(sender),
                )))
                .chain(content)
                .chain(std::iter::once(Content::Text("</channel_message>".into())))
                .collect();
            }
            Self::Agent { source } => ("agent_message", source, String::new()),
            Self::AgentFinished { execution, result } => (
                "agent_finished",
                execution,
                format!(" status='{}'", crate::escape_xml(&format!("{result:?}"))),
            ),
            Self::RequestCancelled { request } => ("request_cancelled", request, String::new()),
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
