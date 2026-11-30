//! Frozen schema-27 model for offline decoding and migration only.
use ash_core::{
    AppError, AshError, BranchId, Content, Input, MessageId, PartId, ProviderData, QueueOrder,
    SessionId, StopReason, ToolCallId, ToolProgress, Usage,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub(crate) enum MessageResult {
    Yielded,
    Stopped(StopReason),
    Cancelled,
    /// Materialized history from editing an earlier input; not a model invocation.
    Preserved,
    Interrupted,
    Truncated,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    pub id: PartId,
    pub body: PartBody,
    pub provider: Option<ProviderData>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PartBody {
    Received {
        input_ids: Vec<MessageId>,
    },
    ContextBaseline {
        values: Vec<ash_core::ContextRecord>,
        system: String,
    },
    Context {
        update: ash_core::ContextRecord,
    },
    ResponseEnd {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        budget: Option<ash_core::BudgetCheckpoint>,
    },
    ContinuationReset,
    Text {
        text: String,
    },
    Image {
        media_type: String,
        data: std::sync::Arc<[u8]>,
        alt: Option<String>,
    },
    Reasoning {
        text: String,
        elapsed_seconds: u64,
    },
    Tool {
        call_id: ToolCallId,
        name: String,
        preview: Box<ash_core::ToolPreview>,
        progress: ToolProgress,
    },
    Summary {
        progress: SummaryProgress,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SummaryProgress {
    Running {
        started_at: String,
    },
    Finished {
        text: String,
        covered_through: MessageId,
        covered_part: Option<PartId>,
        elapsed_seconds: u64,
    },
    Failed {
        elapsed_seconds: u64,
        error: String,
    },
    Cancelled {
        elapsed_seconds: u64,
    },
}

impl Part {
    #[cfg(test)]
    pub fn new(body: PartBody) -> Self {
        Self {
            id: PartId::new(),
            body,
            provider: None,
        }
    }

    #[cfg(test)]
    pub fn text(text: impl Into<String>) -> Self {
        Self::new(PartBody::Text { text: text.into() })
    }

    pub fn is_confirmable(&self) -> bool {
        if let PartBody::Received { input_ids } = &self.body {
            return !input_ids.is_empty()
                && input_ids
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    == input_ids.len();
        }
        !matches!(
            self.body,
            PartBody::Tool {
                progress: ToolProgress::Preparing { .. } | ToolProgress::Running { .. },
                ..
            } | PartBody::Summary {
                progress: SummaryProgress::Running { .. },
                ..
            }
        )
    }

    pub fn content(&self) -> Option<Content> {
        match &self.body {
            PartBody::Text { text } => Some(Content::Text(text.clone())),
            PartBody::Image {
                media_type, data, ..
            } => Some(Content::Image {
                media_type: media_type.clone(),
                data: data.clone(),
            }),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MessageRef {
    pub session_id: SessionId,
    pub message_id: MessageId,
    pub part_id: Option<PartId>,
}

/// A reference to a specific Part; unlike MessageRef, its Part identity is mandatory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartRef {
    pub session_id: SessionId,
    pub message_id: MessageId,
    pub part_id: PartId,
}

impl From<PartRef> for MessageRef {
    fn from(value: PartRef) -> Self {
        Self {
            session_id: value.session_id,
            message_id: value.message_id,
            part_id: Some(value.part_id),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Delivery {
    Queued,
    Claimed { by: MessageId },
    Consumed { by: PartRef },
    Withdrawn { at: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MessageExecution {
    Running {
        started_at: String,
        usage: Usage,
    },
    Finished {
        started_at: String,
        finished_at: String,
        result: MessageResult,
        usage: Usage,
    },
}
impl MessageExecution {
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }
    pub fn result(&self) -> Option<&MessageResult> {
        match self {
            Self::Running { .. } => None,
            Self::Finished { result, .. } => Some(result),
        }
    }
}

/// Role-specific facts. Delivery and execution cannot coexist on one message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case", deny_unknown_fields)]
pub enum MessageState {
    Input {
        order: QueueOrder,
        mode: ash_core::InputMode,
        origin: InputOrigin,
        delivery: Delivery,
    },
    Assistant {
        execution: MessageExecution,
    },
    Compaction {
        execution: MessageExecution,
    },
}
impl MessageState {
    #[cfg(test)]
    fn execution_mut(&mut self) -> Option<&mut MessageExecution> {
        match self {
            Self::Input { .. } => None,
            Self::Assistant { execution } | Self::Compaction { execution } => Some(execution),
        }
    }
}

/// Trusted authorship. References describe provenance, never control permissions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InputOrigin {
    User,
    /// A host-authorized continuation, not a new user request.
    Goal {
        revision: u64,
    },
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
            Self::User | Self::Goal { .. } | Self::Channel { .. } => None,
            Self::Agent { source } => Some(source),
            Self::AgentFinished { execution, .. } => Some(execution),
            Self::RequestCancelled { request } => Some(request),
        }
    }
}

/// A cursor into a shared message tree, and the scope of its pending queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Branch {
    pub id: BranchId,
    pub session_id: SessionId,
    pub fork_message_id: Option<MessageId>,
    pub head_message_id: Option<MessageId>,
}
impl Branch {
    #[cfg(test)]
    pub fn root(id: BranchId, session_id: SessionId) -> Self {
        Self {
            id,
            session_id,
            fork_message_id: None,
            head_message_id: None,
        }
    }

    /// Attach a queued input and its execution without changing the shared prefix.
    /// The Store additionally checks selection, FIFO, reservations and ID uniqueness
    /// in the transaction that persists both messages and this cursor.
    #[cfg(test)]
    pub fn claim(
        &mut self,
        input: &mut Message,
        assistant_id: MessageId,
        started_at: String,
    ) -> Result<Message, AshError> {
        input.validate()?;
        if input.session_id != self.session_id
            || input.branch_id != self.id
            || input.parent_id.is_some()
            || input.id == assistant_id
            || self.head_message_id == Some(input.id)
            || self.head_message_id == Some(assistant_id)
        {
            return Err(AppError::Conflict.into());
        }
        let assistant = Message {
            id: assistant_id,
            session_id: self.session_id,
            branch_id: self.id,
            parent_id: Some(input.id),
            parts: Vec::new(),
            state: MessageState::Assistant {
                execution: MessageExecution::Running {
                    started_at: started_at.clone(),
                    usage: Usage::default(),
                },
            },
            reply_to: Some(input.reference(None)),
            created_at: started_at,
        };
        let MessageState::Input {
            delivery: delivery @ Delivery::Queued,
            ..
        } = &mut input.state
        else {
            return Err(AppError::Conflict.into());
        };
        input.parent_id = self.head_message_id;
        *delivery = Delivery::Claimed { by: assistant_id };
        self.head_message_id = Some(assistant_id);
        Ok(assistant)
    }
}

/// One durable message. Parts are ordered exclusively by their array position.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: MessageId,
    pub session_id: SessionId,
    pub branch_id: BranchId,
    pub parent_id: Option<MessageId>,
    pub parts: Vec<Part>,
    pub state: MessageState,
    pub reply_to: Option<MessageRef>,
    pub created_at: String,
}
impl Message {
    pub fn input_mode(&self) -> Option<ash_core::InputMode> {
        match self.state {
            MessageState::Input { mode, .. } => Some(mode),
            _ => None,
        }
    }
    pub fn origin(&self) -> Option<&InputOrigin> {
        match &self.state {
            MessageState::Input { origin, .. } => Some(origin),
            _ => None,
        }
    }
    #[cfg(test)]
    pub fn input(
        id: MessageId,
        session_id: SessionId,
        branch_id: BranchId,
        input: Input,
        order: QueueOrder,
        created_at: String,
    ) -> Self {
        Self {
            id,
            session_id,
            branch_id,
            parent_id: None,
            parts: input
                .content
                .into_iter()
                .map(|content| {
                    Part::new(match content {
                        Content::Text(text) => PartBody::Text { text },
                        Content::Image { media_type, data } => PartBody::Image {
                            media_type,
                            data,
                            alt: None,
                        },
                    })
                })
                .collect(),
            state: MessageState::Input {
                order,
                mode: ash_core::InputMode::Followup,
                origin: InputOrigin::User,
                delivery: Delivery::Queued,
            },
            reply_to: None,
            created_at,
        }
    }
    #[cfg(test)]
    pub fn compaction(id: MessageId, branch: &Branch, started_at: String) -> Self {
        Self {
            id,
            session_id: branch.session_id,
            branch_id: branch.id,
            parent_id: branch.head_message_id,
            parts: Vec::new(),
            state: MessageState::Compaction {
                execution: MessageExecution::Running {
                    started_at: started_at.clone(),
                    usage: Usage::default(),
                },
            },
            reply_to: None,
            created_at: started_at,
        }
    }
    pub fn delivery(&self) -> Option<&Delivery> {
        match &self.state {
            MessageState::Input { delivery, .. } => Some(delivery),
            _ => None,
        }
    }
    pub fn execution(&self) -> Option<&MessageExecution> {
        match &self.state {
            MessageState::Assistant { execution } | MessageState::Compaction { execution } => {
                Some(execution)
            }
            MessageState::Input { .. } => None,
        }
    }
    pub fn is_running(&self) -> bool {
        self.execution().is_some_and(MessageExecution::is_running)
    }
    pub fn input_content(&self) -> Input {
        Input {
            content: self.parts.iter().filter_map(Part::content).collect(),
        }
    }
    pub fn result(&self) -> Option<&MessageResult> {
        self.execution().and_then(MessageExecution::result)
    }
    pub fn reference(&self, part_id: Option<PartId>) -> MessageRef {
        MessageRef {
            session_id: self.session_id,
            message_id: self.id,
            part_id,
        }
    }
    #[cfg(test)]
    pub fn finish(
        &mut self,
        result: MessageResult,
        finished_at: String,
        usage: Usage,
    ) -> Result<(), AshError> {
        let Some(execution) = self.state.execution_mut() else {
            return Err(AppError::Conflict.into());
        };
        let MessageExecution::Running {
            started_at,
            usage: current,
        } = execution
        else {
            return Err(AppError::Conflict.into());
        };
        if finished_at < *started_at || !usage.covers(*current) {
            return Err(AppError::Conflict.into());
        }
        *execution = MessageExecution::Finished {
            started_at: started_at.clone(),
            finished_at,
            result,
            usage,
        };
        Ok(())
    }
    #[cfg(test)]
    pub fn withdraw(&mut self, at: String) -> Result<(), AshError> {
        let MessageState::Input {
            delivery, origin, ..
        } = &mut self.state
        else {
            return Err(AppError::Busy.into());
        };
        if !matches!(delivery, Delivery::Queued) || !matches!(origin, InputOrigin::User) {
            return Err(AppError::Busy.into());
        }
        *delivery = Delivery::Withdrawn { at };
        Ok(())
    }
    #[cfg(test)]
    pub fn consume(&mut self, by: PartRef) -> Result<(), AshError> {
        let MessageState::Input { delivery, .. } = &mut self.state else {
            return Err(AppError::Conflict.into());
        };
        if !matches!(delivery, Delivery::Queued) || by.session_id != self.session_id {
            return Err(AppError::Conflict.into());
        }
        *delivery = Delivery::Consumed { by };
        Ok(())
    }
    pub fn validate(&self) -> Result<(), AshError> {
        let valid_content = match &self.state {
            MessageState::Input {
                order,
                delivery,
                mode,
                origin,
            } => {
                order.0 > 0
                    && match origin {
                        InputOrigin::AgentFinished { .. } => {
                            matches!(
                                mode,
                                ash_core::InputMode::Inject | ash_core::InputMode::Followup
                            )
                        }
                        InputOrigin::RequestCancelled { .. } => {
                            *mode == ash_core::InputMode::Inject
                        }
                        _ => true,
                    }
                    && (matches!(delivery, Delivery::Claimed { .. }) || self.parent_id.is_none())
                    && self.parts.iter().all(|part| {
                        matches!(part.body, PartBody::Text { .. } | PartBody::Image { .. })
                            && part.provider.is_none()
                    })
            }
            MessageState::Assistant { .. } | MessageState::Compaction { .. } => true,
        };
        let mut ids = std::collections::HashSet::new();
        if !valid_content
            || self.parent_id == Some(self.id)
            || self.parts.iter().any(|part| !ids.insert(part.id))
        {
            return Err(AppError::Conflict.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserved_result_round_trips_in_the_historical_format() {
        let encoded = serde_json::to_value(MessageResult::Preserved).unwrap();
        assert_eq!(encoded, serde_json::json!({"kind": "preserved"}));
        assert_eq!(
            serde_json::from_value::<MessageResult>(encoded).unwrap(),
            MessageResult::Preserved
        );
    }

    #[test]
    fn goal_origin_round_trips_without_an_agent_reference() {
        let origin = InputOrigin::Goal { revision: u64::MAX };
        assert!(origin.source().is_none());
        let encoded = serde_json::to_value(&origin).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({"kind":"goal","revision":u64::MAX})
        );
        assert_eq!(
            serde_json::from_value::<InputOrigin>(encoded).unwrap(),
            origin
        );
        assert!(serde_json::from_value::<InputOrigin>(
            serde_json::json!({"kind":"goal","revision":1,"source":{}})
        )
        .is_err());
    }
}
