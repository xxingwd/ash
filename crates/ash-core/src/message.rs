use crate::{
    AppError, AshError, BranchId, Content, Input, Item, QueueOrder, SessionId, StopReason,
    ToolCall, ToolCallId, ToolOutput, Usage,
};
use serde::{Deserialize, Serialize};

use crate::{MessageId, PartId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    Normal,
    Compaction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum MessageResult {
    Yielded,
    Stopped(StopReason),
    Cancelled,
    /// Materialized history from editing an earlier input; not a model invocation.
    Preserved,
    Interrupted,
    Truncated,
    Failed(String),
}
impl MessageResult {
    pub fn pauses_queue(&self) -> bool {
        matches!(self, Self::Failed(_) | Self::Interrupted)
    }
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
    pub fn usage(&self) -> Usage {
        match self {
            Self::Running { usage, .. } | Self::Finished { usage, .. } => *usage,
        }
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
        mode: crate::InputMode,
        origin: crate::InputOrigin,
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
    fn execution_mut(&mut self) -> Option<&mut MessageExecution> {
        match self {
            Self::Input { .. } => None,
            Self::Assistant { execution } | Self::Compaction { execution } => Some(execution),
        }
    }
}

/// Stored with its Part, interpreted only by the originating provider adapter.
/// Public DTOs deliberately have no equivalent field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderData {
    pub tools_hash: Option<String>,
    pub route: String,
    pub protocol: String,
    pub model: String,
    pub data: serde_json::Value,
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
        values: Vec<crate::ContextRecord>,
        system: String,
    },
    Context {
        update: crate::ContextRecord,
    },
    ResponseEnd {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        budget: Option<crate::BudgetCheckpoint>,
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
        preview: Box<crate::ToolPreview>,
        progress: ToolProgress,
    },
    Summary {
        progress: SummaryProgress,
    },
}

impl PartBody {
    /// Prompt-window and provider replay state, excluded from public process views.
    pub fn is_internal(&self) -> bool {
        matches!(
            self,
            Self::ContextBaseline { .. } | Self::ResponseEnd { .. } | Self::ContinuationReset
        )
    }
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ToolProgress {
    Preparing {
        input_text: String,
    },
    Running {
        input: serde_json::Value,
    },
    Finished {
        input: serde_json::Value,
        result: Result<ToolOutput, String>,
    },
}

impl ToolProgress {
    pub fn input_byte_len(&self) -> usize {
        match self {
            Self::Preparing { input_text } => input_text.len(),
            Self::Running { input } | Self::Finished { input, .. } => json_byte_len(input),
        }
    }
}

/// Compact JSON length. `Value`'s `Display` uses the same writer, without allocating it.
fn json_byte_len(value: &serde_json::Value) -> usize {
    let mut counter = crate::ByteCount(0);
    let _ = serde_json::to_writer(&mut counter, value);
    counter.0
}

impl Part {
    /// Owned payload bytes, counting image content without JSON integer arrays.
    pub fn byte_len(&self) -> usize {
        let payload = match &self.body {
            PartBody::ContextBaseline { values, system } => values
                .iter()
                .map(crate::ContextRecord::byte_len)
                .fold(system.len(), usize::saturating_add),
            PartBody::Context { update } => update.byte_len(),
            PartBody::ResponseEnd { budget } => budget.as_ref().map_or(0, |checkpoint| {
                let mut count = crate::ByteCount(0);
                let _ = serde_json::to_writer(&mut count, checkpoint);
                count.0
            }),
            PartBody::ContinuationReset => 0,
            PartBody::Received { input_ids } => input_ids.len() * std::mem::size_of::<MessageId>(),
            PartBody::Text { text } | PartBody::Reasoning { text, .. } => text.len(),
            PartBody::Summary { progress } => match progress {
                SummaryProgress::Running { started_at } => started_at.len(),
                SummaryProgress::Finished { text, .. } => text.len(),
                SummaryProgress::Failed { error, .. } => error.len(),
                SummaryProgress::Cancelled { .. } => 0,
            },
            PartBody::Image {
                media_type,
                data,
                alt,
            } => media_type
                .len()
                .saturating_add(data.len())
                .saturating_add(alt.as_ref().map_or(0, String::len)),
            PartBody::Tool {
                call_id,
                name,
                preview,
                progress,
            } => {
                let payload = match progress {
                    ToolProgress::Preparing { input_text } => input_text.len(),
                    ToolProgress::Running { input } => json_byte_len(input),
                    ToolProgress::Finished { input, result } => json_byte_len(input)
                        .saturating_add(match result {
                            Ok(output) => output.byte_len(),
                            Err(error) => error.len(),
                        }),
                };
                call_id
                    .as_str()
                    .len()
                    .saturating_add(name.len())
                    .saturating_add(preview.byte_len())
                    .saturating_add(payload)
            }
        };
        let provider = self.provider.as_ref().map_or(0, |data| {
            data.route
                .len()
                .saturating_add(data.protocol.len())
                .saturating_add(data.model.len())
                .saturating_add(data.tools_hash.as_ref().map_or(0, String::len))
                .saturating_add(json_byte_len(&data.data))
        });
        std::mem::size_of::<Self>()
            .saturating_add(payload)
            .saturating_add(provider)
    }

    pub fn new(body: PartBody) -> Self {
        Self {
            id: PartId::new(),
            body,
            provider: None,
        }
    }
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
    pub fn summary(&self) -> Option<(&str, MessageId)> {
        match &self.body {
            PartBody::Summary {
                progress:
                    SummaryProgress::Finished {
                        text,
                        covered_through,
                        ..
                    },
            } => Some((text, *covered_through)),
            _ => None,
        }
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
    pub fn tool_call(&self) -> Option<ToolCall> {
        match &self.body {
            PartBody::Tool {
                call_id,
                name,
                progress: ToolProgress::Finished { input, result },
                ..
            } => Some(ToolCall {
                id: call_id.clone(),
                name: name.clone(),
                arguments: input.clone(),
                result: result.clone(),
            }),
            _ => None,
        }
    }
    /// Project into a provider request after invalidating changed context prefixes.
    /// Opaque data must never cross a route, protocol or model boundary.
    pub fn model_items(&self, route: &str, protocol: &str, model: &str) -> Vec<Item> {
        let mut items = match &self.body {
            PartBody::Context { update } => vec![Item::Context(update.clone())],
            PartBody::ResponseEnd { .. } => vec![Item::ResponseEnd],
            PartBody::ContinuationReset => vec![Item::ContinuationReset],
            PartBody::Text { text } => vec![Item::Text(text.clone())],
            PartBody::Reasoning {
                text,
                elapsed_seconds,
            } if !text.is_empty() => vec![Item::Thought {
                text: text.clone(),
                elapsed_seconds: *elapsed_seconds,
            }],
            PartBody::Tool { .. } => self.tool_call().map(Item::ToolCall).into_iter().collect(),
            _ => Vec::new(),
        };
        if let Some(data) = self
            .provider
            .as_ref()
            .filter(|data| data.route == route && data.protocol == protocol && data.model == model)
        {
            items.push(Item::Continuation(crate::Continuation {
                tools_hash: data.tools_hash.clone(),
                protocol: data.protocol.clone(),
                model: data.model.clone(),
                data: data.data.clone(),
            }));
        }
        items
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
    pub fn input_mode(&self) -> Option<crate::InputMode> {
        match self.state {
            MessageState::Input { mode, .. } => Some(mode),
            _ => None,
        }
    }
    pub fn origin(&self) -> Option<&crate::InputOrigin> {
        match &self.state {
            MessageState::Input { origin, .. } => Some(origin),
            _ => None,
        }
    }
    pub fn source(&self) -> Option<&MessageRef> {
        self.origin().and_then(crate::InputOrigin::source)
    }
    pub fn model_input(&self) -> Input {
        let input = self.input_content();
        match self.origin() {
            Some(origin @ crate::InputOrigin::Channel { .. }) => Input {
                content: std::iter::once(Content::Text(format!(
                    "<request request_id=\"{}\">",
                    self.id
                )))
                .chain(origin.model_content(input.content))
                .chain(std::iter::once(Content::Text("</request>".into())))
                .collect(),
            },
            Some(origin) => Input {
                content: origin.model_content(input.content),
            },
            None => input,
        }
    }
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
                mode: crate::InputMode::Followup,
                origin: crate::InputOrigin::User,
                delivery: Delivery::Queued,
            },
            reply_to: None,
            created_at,
        }
    }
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
    pub fn role(&self) -> Role {
        match self.state {
            MessageState::Input { .. } => Role::User,
            MessageState::Assistant { .. } => Role::Assistant,
            MessageState::Compaction { .. } => Role::System,
        }
    }
    pub fn kind(&self) -> MessageKind {
        match self.state {
            MessageState::Input { .. } | MessageState::Assistant { .. } => MessageKind::Normal,
            MessageState::Compaction { .. } => MessageKind::Compaction,
        }
    }
    pub fn queue_order(&self) -> Option<QueueOrder> {
        match self.state {
            MessageState::Input { order, .. } => Some(order),
            _ => None,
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
    pub fn is_pending(&self) -> bool {
        matches!(self.delivery(), Some(Delivery::Queued))
    }
    pub fn is_running(&self) -> bool {
        self.execution().is_some_and(MessageExecution::is_running)
    }
    pub fn input_content(&self) -> Input {
        Input {
            content: self.parts.iter().filter_map(Part::content).collect(),
        }
    }
    pub fn usage(&self) -> Usage {
        self.execution()
            .map(MessageExecution::usage)
            .unwrap_or_default()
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
    pub fn part_reference(&self, part_id: PartId) -> PartRef {
        PartRef {
            session_id: self.session_id,
            message_id: self.id,
            part_id,
        }
    }
    pub fn confirm(&mut self, parts: Vec<Part>, usage: Usage) -> Result<(), AshError> {
        let Some(MessageExecution::Running { usage: current, .. }) = self.state.execution_mut()
        else {
            return Err(AppError::Conflict.into());
        };
        if !usage.covers(*current) {
            return Err(AppError::Conflict.into());
        }
        let mut ids = self
            .parts
            .iter()
            .map(|part| part.id)
            .collect::<std::collections::HashSet<_>>();
        if parts
            .iter()
            .any(|part| !part.is_confirmable() || !ids.insert(part.id))
        {
            return Err(AppError::Conflict.into());
        }
        self.parts.extend(parts);
        *current = usage;
        Ok(())
    }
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
    pub fn withdraw(&mut self, at: String) -> Result<(), AshError> {
        let MessageState::Input {
            delivery, origin, ..
        } = &mut self.state
        else {
            return Err(AppError::Busy.into());
        };
        if !matches!(delivery, Delivery::Queued) || !matches!(origin, crate::InputOrigin::User) {
            return Err(AppError::Busy.into());
        }
        *delivery = Delivery::Withdrawn { at };
        Ok(())
    }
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
                        crate::InputOrigin::AgentFinished { .. } => {
                            matches!(mode, crate::InputMode::Inject | crate::InputMode::Followup)
                        }
                        crate::InputOrigin::RequestCancelled { .. } => {
                            *mode == crate::InputMode::Inject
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
    use serde_json::json;

    #[test]
    fn context_parts_preserve_the_frozen_system_body_and_update_message() {
        let record = crate::ContextRecord {
            update: crate::ContextUpdate::Section {
                source: "module".into(),
                key: "guidance".into(),
                text: Some("typed source".into()),
            },
            text: "frozen section body".into(),
            model_text: "frozen update message".into(),
        };
        let baseline = PartBody::ContextBaseline {
            values: vec![record.clone()],
            system: "frozen complete system".into(),
        };
        let update = PartBody::Context {
            update: record.clone(),
        };
        insta::assert_json_snapshot!([&baseline, &update], @r#"
        [
          {
            "kind": "context_baseline",
            "values": [
              {
                "update": {
                  "kind": "section",
                  "source": "module",
                  "key": "guidance",
                  "text": "typed source"
                },
                "text": "frozen section body",
                "model_text": "frozen update message"
              }
            ],
            "system": "frozen complete system"
          },
          {
            "kind": "context",
            "update": {
              "update": {
                "kind": "section",
                "source": "module",
                "key": "guidance",
                "text": "typed source"
              },
              "text": "frozen section body",
              "model_text": "frozen update message"
            }
          }
        ]
        "#);
        for body in [&baseline, &update] {
            let stored = serde_json::to_value(body).unwrap();
            assert_eq!(serde_json::from_value::<PartBody>(stored).unwrap(), *body);
        }
        assert!(Part::new(baseline)
            .model_items("route", "protocol", "model")
            .is_empty());
        assert_eq!(
            Part::new(update).model_items("route", "protocol", "model"),
            [Item::Context(record)]
        );
    }

    #[test]
    fn context_baselines_require_a_frozen_system_and_records_require_both_text_fields() {
        let record: crate::ContextRecord =
            crate::ContextUpdate::Instructions { files: vec![] }.into();
        let baseline = serde_json::json!({
            "kind": "context_baseline", "values": [record], "system": "frozen system"
        });
        let mut missing_system = baseline.clone();
        missing_system.as_object_mut().unwrap().remove("system");
        assert!(serde_json::from_value::<PartBody>(missing_system).is_err());
        for field in ["text", "model_text"] {
            let mut missing_text = baseline.clone();
            missing_text["values"][0]
                .as_object_mut()
                .unwrap()
                .remove(field);
            assert!(serde_json::from_value::<PartBody>(missing_text).is_err());
        }
    }

    #[test]
    fn response_boundaries_and_continuation_resets_are_durable_model_items() {
        let markers = [
            PartBody::ResponseEnd { budget: None },
            PartBody::ContinuationReset,
        ];
        insta::assert_json_snapshot!(markers, @r#"
        [
          {
            "kind": "response_end"
          },
          {
            "kind": "continuation_reset"
          }
        ]
        "#);
        for (body, item) in markers
            .into_iter()
            .zip([Item::ResponseEnd, Item::ContinuationReset])
        {
            let restored: PartBody =
                serde_json::from_value(serde_json::to_value(&body).unwrap()).unwrap();
            assert_eq!(restored, body);
            let part = Part::new(restored);
            assert!(part.is_confirmable());
            assert_eq!(part.byte_len(), std::mem::size_of::<Part>());
            assert_eq!(part.model_items("route", "protocol", "model"), [item]);
        }
    }

    #[test]
    fn baseline_byte_lengths_include_the_complete_frozen_system() {
        let empty = Part::new(PartBody::ContextBaseline {
            values: vec![],
            system: String::new(),
        });
        let full = Part::new(PartBody::ContextBaseline {
            values: vec![],
            system: "x".repeat(10_000),
        });
        assert_eq!(full.byte_len(), empty.byte_len() + 10_000);
    }

    #[test]
    fn input_modes_round_trip_and_default_to_followup() {
        for (mode, expected) in [
            (crate::InputMode::Followup, "followup"),
            (crate::InputMode::Steer, "steer"),
            (crate::InputMode::Inject, "inject"),
        ] {
            assert_eq!(serde_json::to_value(mode).unwrap(), json!(expected));
            assert_eq!(
                serde_json::from_value::<crate::InputMode>(json!(expected)).unwrap(),
                mode
            );
        }
        assert_eq!(queued().input_mode(), Some(crate::InputMode::Followup));
    }

    #[test]
    fn completion_reports_allow_independent_followups_but_not_steering() {
        for (mode, valid) in [
            (crate::InputMode::Inject, true),
            (crate::InputMode::Followup, true),
            (crate::InputMode::Steer, false),
        ] {
            let mut message = queued();
            if let MessageState::Input {
                mode: current,
                origin,
                ..
            } = &mut message.state
            {
                *current = mode;
                *origin = crate::InputOrigin::AgentFinished {
                    execution: running().reference(None),
                    result: MessageResult::Stopped(crate::StopReason::EndTurn),
                };
            }
            assert_eq!(message.validate().is_ok(), valid, "{mode:?}");
        }
    }

    #[test]
    fn cancellation_notices_remain_non_waking_injections() {
        let mut message = queued();
        if let MessageState::Input { origin, .. } = &mut message.state {
            *origin = crate::InputOrigin::RequestCancelled {
                request: running().reference(None),
            };
        }
        assert!(message.validate().is_err());
        if let MessageState::Input { mode, .. } = &mut message.state {
            *mode = crate::InputMode::Inject;
        }
        assert!(message.validate().is_ok());
    }

    #[test]
    fn preserved_result_round_trips_as_its_own_execution_outcome() {
        let encoded = serde_json::to_value(MessageResult::Preserved).unwrap();
        assert_eq!(encoded, json!({"kind": "preserved"}));
        assert_eq!(
            serde_json::from_value::<MessageResult>(encoded).unwrap(),
            MessageResult::Preserved
        );
    }

    #[test]
    fn consumed_delivery_requires_a_part_without_changing_valid_json() {
        let by = PartRef {
            session_id: SessionId::new(),
            message_id: MessageId::new(),
            part_id: PartId::new(),
        };
        let expected = serde_json::json!({"kind":"consumed", "by": MessageRef::from(by.clone())});
        let delivery = Delivery::Consumed { by };
        assert_eq!(serde_json::to_value(&delivery).unwrap(), expected);
        assert_eq!(
            serde_json::from_value::<Delivery>(expected.clone()).unwrap(),
            delivery
        );
        let mut missing = expected.clone();
        missing["by"].as_object_mut().unwrap().remove("part_id");
        assert!(serde_json::from_value::<Delivery>(missing).is_err());
        let mut null = expected;
        null["by"]["part_id"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<Delivery>(null).is_err());
    }

    #[test]
    fn live_summaries_cannot_be_confirmed_and_require_explicit_progress() {
        assert!(serde_json::from_value::<PartBody>(json!({
            "kind": "summary", "text": "old summary", "covered_through": MessageId::new(),
        }))
        .is_err());
        let part = Part::new(PartBody::Summary {
            progress: SummaryProgress::Running {
                started_at: String::new(),
            },
        });
        assert!(!part.is_confirmable());
        assert_eq!(part.summary(), None);
    }

    #[test]
    fn received_parts_have_only_local_identities_and_require_a_nonempty_unique_batch() {
        let id = MessageId::from(uuid::Uuid::from_u128(1));
        insta::assert_json_snapshot!(PartBody::Received { input_ids: vec![id] }, @r#"
        {
          "kind": "received",
          "input_ids": [
            "00000000-0000-0000-0000-000000000001"
          ]
        }
        "#);
        for ids in [vec![], vec![id, id]] {
            assert!(!Part::new(PartBody::Received { input_ids: ids }).is_confirmable());
        }
        assert!(Part::new(PartBody::Received {
            input_ids: vec![id]
        })
        .is_confirmable());
    }

    #[test]
    fn json_byte_len_matches_compact_display_without_allocating_the_string() {
        for value in [
            json!(null),
            json!("quote \" and 界"),
            json!({"nested": [1, true]}),
        ] {
            assert_eq!(json_byte_len(&value), value.to_string().len());
        }
    }

    #[test]
    fn role_state_roundtrips_and_rejects_mixed_delivery_and_execution() {
        let input = queued();
        let assistant = running();
        let compaction = Message::compaction(
            MessageId::new(),
            &Branch::root(input.branch_id, input.session_id),
            "2026-10-19T00:00:01Z".into(),
        );
        for message in [input.clone(), assistant, compaction] {
            let encoded = serde_json::to_value(&message).unwrap();
            let restored: Message = serde_json::from_value(encoded).unwrap();
            assert_eq!(restored, message);
            restored.validate().unwrap();
        }
        let mut invalid = serde_json::to_value(&input).unwrap();
        invalid["state"]["execution"] = serde_json::to_value(running().execution()).unwrap();
        assert!(serde_json::from_value::<Message>(invalid).is_err());
        let mut invalid = serde_json::to_value(running()).unwrap();
        invalid["state"]["delivery"] = json!({"kind": "queued"});
        assert!(serde_json::from_value::<Message>(invalid).is_err());
    }

    fn queued() -> Message {
        Message::input(
            MessageId::new(),
            SessionId::new(),
            BranchId::new(),
            Input::user("question"),
            QueueOrder(7),
            "2026-10-19T00:00:00Z".into(),
        )
    }
    fn running() -> Message {
        let mut input = queued();
        let mut branch = Branch::root(input.branch_id, input.session_id);
        branch
            .claim(&mut input, MessageId::new(), "2026-10-19T00:00:01Z".into())
            .unwrap()
    }
    fn usage() -> Usage {
        Usage {
            input_tokens: 7,
            output_tokens: 3,
            generation_ms: 10,
        }
    }
    fn tool() -> Part {
        Part::new(PartBody::Tool {
            preview: Default::default(),
            call_id: ToolCallId::from_provider("call-a"),
            name: "read".into(),
            progress: ToolProgress::Finished {
                input: json!({"path":"README.md"}),
                result: Ok(ToolOutput::from("contents")),
            },
        })
    }

    #[test]
    fn claiming_attaches_to_branch_head_and_preserves_fifo_identity() {
        let mut input = queued();
        let head = MessageId::new();
        let mut branch = Branch {
            head_message_id: Some(head),
            ..Branch::root(input.branch_id, input.session_id)
        };
        let assistant = branch
            .claim(&mut input, MessageId::new(), "2026-10-19T00:00:01Z".into())
            .unwrap();
        assert_eq!(input.queue_order(), Some(QueueOrder(7)));
        assert_eq!(
            input.delivery(),
            Some(&Delivery::Claimed { by: assistant.id })
        );
        assert_eq!(input.parent_id, Some(head));
        assert_eq!(assistant.parent_id, Some(input.id));
        assert_eq!(assistant.reply_to, Some(input.reference(None)));
        assert_eq!(branch.head_message_id, Some(assistant.id));
        assert!(assistant.parts.is_empty() && assistant.is_running());
        let before = (input.clone(), branch.clone());
        assert!(branch
            .claim(&mut input, MessageId::new(), String::new())
            .is_err());
        assert_eq!((input.clone(), branch), before);
        input.validate().unwrap();
        assistant.validate().unwrap();
    }

    #[test]
    fn branching_keeps_the_shared_message_and_old_queue_unchanged() {
        let shared = running();
        let old_branch = Branch {
            head_message_id: Some(shared.id),
            ..Branch::root(shared.branch_id, shared.session_id)
        };
        let mut fork = Branch {
            id: BranchId::new(),
            session_id: shared.session_id,
            fork_message_id: Some(shared.id),
            head_message_id: Some(shared.id),
        };
        let mut old_input = Message::input(
            MessageId::new(),
            shared.session_id,
            old_branch.id,
            Input::user("old queue"),
            QueueOrder(1),
            String::new(),
        );
        let original = old_input.clone();
        assert!(fork
            .claim(&mut old_input, MessageId::new(), String::new())
            .is_err());
        assert_eq!(old_input, original);
        let mut new_input = Message::input(
            MessageId::new(),
            shared.session_id,
            fork.id,
            Input::user("new branch"),
            QueueOrder(1),
            String::new(),
        );
        let assistant = fork
            .claim(&mut new_input, MessageId::new(), String::new())
            .unwrap();
        assert_eq!(new_input.parent_id, Some(shared.id));
        assert_eq!(old_branch.head_message_id, Some(shared.id));
        assert_eq!(fork.head_message_id, Some(assistant.id));
        assert_eq!(shared.branch_id, old_branch.id);
    }

    #[test]
    fn channel_input_projects_trusted_identity_and_a_stable_reply_reference() {
        let mut message = queued();
        if let MessageState::Input { origin, .. } = &mut message.state {
            *origin = crate::InputOrigin::Channel {
                channel_id: "channel\"<&".into(),
                sender: "sender\"<&".into(),
            };
        }
        let input = message.model_input();
        assert_eq!(
            input.content.first(),
            Some(&Content::Text(format!(
                "<request request_id=\"{}\">",
                message.id
            )))
        );
        assert_eq!(input.content[1],Content::Text("<channel_message channel=\"channel&quot;&lt;&amp;\" sender=\"sender&quot;&lt;&amp;\">".into()));
        assert_eq!(
            input.content.last(),
            Some(&Content::Text("</request>".into()))
        );
        assert!(message.source().is_none());
        assert!(message.withdraw("later".into()).is_err());
    }

    #[test]
    fn withdrawing_or_consuming_preserves_the_original_fifo_order() {
        let mut input = queued();
        input.withdraw("later".into()).unwrap();
        assert_eq!(input.queue_order(), Some(QueueOrder(7)));
        assert!(!input.is_pending());
        let mut agent = queued();
        if let MessageState::Input { origin, .. } = &mut agent.state {
            *origin = crate::InputOrigin::Agent {
                source: running().reference(Some(PartId::new())),
            };
        }
        let consumer = PartRef {
            session_id: agent.session_id,
            message_id: MessageId::new(),
            part_id: PartId::new(),
        };
        assert!(agent.withdraw("later".into()).is_err());
        agent.consume(consumer.clone()).unwrap();
        assert_eq!(agent.delivery(), Some(&Delivery::Consumed { by: consumer }));
        assert_eq!(agent.queue_order(), Some(QueueOrder(7)));
    }

    #[test]
    fn cancellation_keeps_confirmed_prefix_and_hides_late_temporary_parts() {
        let mut message = running();
        message.confirm(vec![tool()], usage()).unwrap();
        message
            .finish(
                MessageResult::Cancelled,
                "2026-10-19T00:00:02Z".into(),
                usage(),
            )
            .unwrap();
        assert_eq!(message.parts.len(), 1);
        assert!(message
            .confirm(vec![Part::text("late response")], usage())
            .is_err());
    }

    #[test]
    fn rejected_confirmation_does_not_modify_parts_or_usage() {
        let mut message = running();
        let part = Part::text("confirmed");
        message.confirm(vec![part.clone()], usage()).unwrap();
        let previous = message.clone();
        assert!(message.confirm(vec![part], usage()).is_err());
        assert_eq!(message, previous);
        assert!(message
            .confirm(vec![Part::text("less usage")], Usage::default())
            .is_err());
        assert_eq!(message, previous);
        let unfinished = Part::new(PartBody::Tool {
            preview: Default::default(),
            call_id: ToolCallId::new(),
            name: "read".into(),
            progress: ToolProgress::Running { input: json!({}) },
        });
        assert!(message.confirm(vec![unfinished], usage()).is_err());
        assert_eq!(message, previous);
    }

    #[test]
    fn input_images_keep_bytes_mime_and_array_order() {
        let content = vec![
            Content::Text("look".into()),
            Content::Image {
                media_type: "image/png".into(),
                data: vec![0, 1, 2, 255].into(),
            },
            Content::Text("then answer".into()),
        ];
        let message = Message::input(
            MessageId::new(),
            SessionId::new(),
            BranchId::new(),
            Input {
                content: content.clone(),
            },
            QueueOrder(1),
            String::new(),
        );
        let restored: Message =
            serde_json::from_value(serde_json::to_value(&message).unwrap()).unwrap();
        assert_eq!(restored.input_content().content, content);
        assert_eq!(restored.parts, message.parts);
    }

    #[test]
    fn signed_reasoning_round_trips_privately_without_replacing_display_text() {
        let mut part = Part::new(PartBody::Reasoning {
            text: "displayed reasoning".into(),
            elapsed_seconds: 2,
        });
        part.provider = Some(ProviderData {
            tools_hash: None,
            route: "provider/model".into(),
            protocol: "anthropic".into(),
            model: "api-model".into(),
            data: json!({"type":"thinking","thinking":"exact thinking","signature":"private-signature"}),
        });
        let restored: Part = serde_json::from_value(serde_json::to_value(&part).unwrap()).unwrap();
        assert_eq!(restored, part);
        let items = restored.model_items("provider/model", "anthropic", "api-model");
        assert!(matches!(&items[0], Item::Thought { text, .. } if text == "displayed reasoning"));
        assert!(
            matches!(&items[1], Item::Continuation(data) if data.data["signature"] == "private-signature")
        );
        for (route, protocol, model) in [
            ("other-provider/model", "anthropic", "api-model"),
            ("provider/model", "responses", "api-model"),
            ("provider/model", "anthropic", "other-model"),
        ] {
            let items = restored.model_items(route, protocol, model);
            assert!(
                matches!(items.as_slice(), [Item::Thought { text, .. }] if text == "displayed reasoning")
            );
        }
    }

    #[test]
    fn provider_data_stored_without_a_tools_hash_still_deserializes() {
        let stored = serde_json::json!({"route":"provider/model","protocol":"anthropic","model":"api-model","data":{}});
        let provider: ProviderData = serde_json::from_value(stored).unwrap();
        assert_eq!(provider.tools_hash, None);
        assert_eq!(provider.route, "provider/model");
    }

    #[test]
    fn failures_pause_the_queue_while_cancellation_and_normal_completion_do_not() {
        assert!(MessageResult::Failed("model configuration".into()).pauses_queue());
        assert!(MessageResult::Interrupted.pauses_queue());
        assert!(!MessageResult::Cancelled.pauses_queue());
        assert!(!MessageResult::Preserved.pauses_queue());
        assert!(!MessageResult::Truncated.pauses_queue());
        assert!(!MessageResult::Stopped(StopReason::EndTurn).pauses_queue());
        assert!(!MessageResult::Yielded.pauses_queue());
    }
}
