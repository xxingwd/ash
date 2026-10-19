use crate::{
    AppError, AshError, BranchId, Content, Input, Item, QueueOrder, SessionId, StopReason,
    ToolCall, ToolCallId, ToolOutput, TurnStats,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Delivery {
    Queued,
    Claimed { by: MessageId },
    Consumed { by: MessageRef },
    Withdrawn { at: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum MessageResult {
    Yielded,
    Stopped(StopReason),
    Cancelled,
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
        usage: TurnStats,
    },
    Finished {
        started_at: String,
        finished_at: String,
        result: MessageResult,
        usage: TurnStats,
    },
}
impl MessageExecution {
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }
    pub fn usage(&self) -> TurnStats {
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

/// Stored with its Part, interpreted only by the originating provider adapter.
/// Public DTOs deliberately have no equivalent field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderData {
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
        progress: ToolProgress,
    },
    Summary {
        text: String,
        covered_through: MessageId,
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

impl Part {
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
        !matches!(
            self.body,
            PartBody::Tool {
                progress: ToolProgress::Preparing { .. } | ToolProgress::Running { .. },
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
    pub fn tool_call(&self) -> Option<ToolCall> {
        match &self.body {
            PartBody::Tool {
                call_id,
                name,
                progress: ToolProgress::Finished { input, result },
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
            || !input.is_pending()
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
            role: Role::Assistant,
            kind: MessageKind::Normal,
            parts: Vec::new(),
            queue_order: None,
            queue: None,
            execution: Some(MessageExecution::Running {
                started_at: started_at.clone(),
                usage: TurnStats::default(),
            }),
            reply_to: Some(input.reference(None)),
            source: None,
            created_at: started_at,
        };
        input.parent_id = self.head_message_id;
        input.queue = Some(Delivery::Claimed { by: assistant_id });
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
    pub role: Role,
    pub kind: MessageKind,
    pub parts: Vec<Part>,
    pub queue_order: Option<QueueOrder>,
    pub queue: Option<Delivery>,
    pub execution: Option<MessageExecution>,
    pub reply_to: Option<MessageRef>,
    pub source: Option<MessageRef>,
    pub created_at: String,
}
impl Message {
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
            role: Role::User,
            kind: MessageKind::Normal,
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
            queue_order: Some(order),
            queue: Some(Delivery::Queued),
            execution: None,
            reply_to: None,
            source: None,
            created_at,
        }
    }
    pub fn is_pending(&self) -> bool {
        matches!(self.queue, Some(Delivery::Queued))
    }
    pub fn is_running(&self) -> bool {
        self.execution
            .as_ref()
            .is_some_and(MessageExecution::is_running)
    }
    pub fn input_content(&self) -> Input {
        Input {
            content: self.parts.iter().filter_map(Part::content).collect(),
        }
    }
    pub fn usage(&self) -> TurnStats {
        self.execution
            .as_ref()
            .map(MessageExecution::usage)
            .unwrap_or_default()
    }
    pub fn result(&self) -> Option<&MessageResult> {
        self.execution.as_ref().and_then(MessageExecution::result)
    }
    pub fn reference(&self, part_id: Option<PartId>) -> MessageRef {
        MessageRef {
            session_id: self.session_id,
            message_id: self.id,
            part_id,
        }
    }
    pub fn confirm(&mut self, parts: Vec<Part>, usage: TurnStats) -> Result<(), AshError> {
        let Some(MessageExecution::Running { usage: current, .. }) = &mut self.execution else {
            return Err(AppError::Conflict.into());
        };
        if usage.input_tokens < current.input_tokens
            || usage.output_tokens < current.output_tokens
            || usage.generation_ms < current.generation_ms
        {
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
        usage: TurnStats,
    ) -> Result<(), AshError> {
        let Some(MessageExecution::Running {
            started_at,
            usage: current,
        }) = &self.execution
        else {
            return Err(AppError::Conflict.into());
        };
        if finished_at < *started_at
            || usage.input_tokens < current.input_tokens
            || usage.output_tokens < current.output_tokens
            || usage.generation_ms < current.generation_ms
        {
            return Err(AppError::Conflict.into());
        }
        self.execution = Some(MessageExecution::Finished {
            started_at: started_at.clone(),
            finished_at,
            result,
            usage,
        });
        Ok(())
    }
    pub fn withdraw(&mut self, at: String) -> Result<(), AshError> {
        if !self.is_pending() || self.source.is_some() {
            return Err(AppError::Busy.into());
        }
        self.queue = Some(Delivery::Withdrawn { at });
        Ok(())
    }
    pub fn consume(&mut self, by: MessageRef) -> Result<(), AshError> {
        if !self.is_pending()
            || self.source.is_none()
            || by.session_id != self.session_id
            || by.part_id.is_none()
        {
            return Err(AppError::Conflict.into());
        }
        self.queue = Some(Delivery::Consumed { by });
        Ok(())
    }
    pub fn validate(&self) -> Result<(), AshError> {
        let valid_role = match self.role {
            Role::User => {
                self.queue.is_some()
                    && self.kind == MessageKind::Normal
                    && self.queue_order.is_some_and(|order| order.0 > 0)
                    && self.execution.is_none()
                    && (matches!(self.queue, Some(Delivery::Claimed { .. }))
                        || self.parent_id.is_none())
                    && self.parts.iter().all(|part| {
                        matches!(part.body, PartBody::Text { .. } | PartBody::Image { .. })
                            && part.provider.is_none()
                    })
            }
            Role::Assistant => {
                self.kind == MessageKind::Normal
                    && self.queue.is_none()
                    && self.queue_order.is_none()
                    && self.execution.is_some()
            }
            Role::System => {
                self.queue.is_none()
                    && self.queue_order.is_none()
                    && self.kind == MessageKind::Compaction
                    && self.execution.is_some()
            }
        };
        let mut ids = std::collections::HashSet::new();
        if !valid_role
            || self.parent_id == Some(self.id)
            || self.parts.iter().any(|part| !ids.insert(part.id))
        {
            return Err(AppError::Conflict.into());
        }
        Ok(())
    }
}

/// Runtime-only overlay. Discarding a failed attempt never edits confirmed Parts.
#[derive(Debug, Default)]
pub struct MessageTail {
    parts: Vec<Part>,
}
impl MessageTail {
    pub fn replace(&mut self, parts: Vec<Part>) {
        self.parts = parts;
    }
    pub fn clear(&mut self) {
        self.parts.clear();
    }
    pub fn view(&self, message: &Message) -> Message {
        let mut view = message.clone();
        if message.is_running() {
            view.parts.extend(self.parts.iter().cloned());
        }
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
    fn usage() -> TurnStats {
        TurnStats {
            input_tokens: 7,
            output_tokens: 3,
            generation_ms: 10,
        }
    }
    fn tool() -> Part {
        Part::new(PartBody::Tool {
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
        assert_eq!(input.queue_order, Some(QueueOrder(7)));
        assert_eq!(input.queue, Some(Delivery::Claimed { by: assistant.id }));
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
    fn withdrawing_or_consuming_preserves_the_original_fifo_order() {
        let mut input = queued();
        input.withdraw("later".into()).unwrap();
        assert_eq!(input.queue_order, Some(QueueOrder(7)));
        assert!(!input.is_pending());
        let mut agent = queued();
        agent.source = Some(running().reference(Some(PartId::new())));
        let consumer = MessageRef {
            session_id: agent.session_id,
            message_id: MessageId::new(),
            part_id: Some(PartId::new()),
        };
        assert!(agent.withdraw("later".into()).is_err());
        agent.consume(consumer.clone()).unwrap();
        assert_eq!(agent.queue, Some(Delivery::Consumed { by: consumer }));
        assert_eq!(agent.queue_order, Some(QueueOrder(7)));
    }

    #[test]
    fn discarding_failed_attempt_removes_only_temporary_text_and_keeps_tool_result() {
        let mut message = running();
        message.confirm(vec![tool()], usage()).unwrap();
        let confirmed = message.clone();
        let mut tail = MessageTail::default();
        tail.replace(vec![Part::text("failed attempt")]);
        let preview = tail.view(&message);
        assert_eq!(preview.parts.len(), 2);
        assert_eq!(preview.parts[0].id, confirmed.parts[0].id);
        tail.clear();
        assert_eq!(tail.view(&message), confirmed);
        let retry = Part::text("new attempt");
        assert_ne!(retry.id, preview.parts[1].id);
        tail.replace(vec![retry]);
        assert_eq!(tail.view(&message).parts.len(), 2);
        assert_eq!(
            message, confirmed,
            "an overlay must never mutate durable history"
        );
    }

    #[test]
    fn cancellation_keeps_confirmed_prefix_and_hides_late_temporary_parts() {
        let mut message = running();
        message.confirm(vec![tool()], usage()).unwrap();
        let mut tail = MessageTail::default();
        tail.replace(vec![Part::text("unconfirmed")]);
        message
            .finish(
                MessageResult::Cancelled,
                "2026-10-19T00:00:02Z".into(),
                usage(),
            )
            .unwrap();
        assert_eq!(tail.view(&message), message);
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
            .confirm(vec![Part::text("less usage")], TurnStats::default())
            .is_err());
        assert_eq!(message, previous);
        let unfinished = Part::new(PartBody::Tool {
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
    fn failures_pause_the_queue_while_cancellation_and_normal_completion_do_not() {
        assert!(MessageResult::Failed("model configuration".into()).pauses_queue());
        assert!(MessageResult::Interrupted.pauses_queue());
        assert!(!MessageResult::Cancelled.pauses_queue());
        assert!(!MessageResult::Truncated.pauses_queue());
        assert!(!MessageResult::Stopped(StopReason::EndTurn).pauses_queue());
        assert!(!MessageResult::Yielded.pauses_queue());
    }
}
