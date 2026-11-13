//! Public read facts. Heavy results, image bytes and provider state have separate reads.
use ash_core::{
    BranchId, ContextUpdate, Message, MessageId, MessageRef, MessageState, Part, PartBody, PartId,
    SessionId, SummaryProgress, ToolCallId, ToolOutput, ToolProgress,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Bounded index of persisted messages across a session’s branches.
#[derive(Debug)]
pub struct DebugMessage {
    pub id: MessageId,
    pub session_id: SessionId,
    pub branch_id: BranchId,
    pub parent_id: Option<MessageId>,
    pub state: MessageState,
    pub reply_to: Option<MessageRef>,
    pub created_at: String,
    pub preview: String,
}

#[derive(Debug)]
pub struct DebugPage {
    pub messages: Vec<DebugMessage>,
    pub before: Option<MessageId>,
}

pub const HISTORY_LIMIT: usize = 20;
/// A client may request fewer messages while the host retains its upper bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct HistoryLimit(u8);
impl HistoryLimit {
    pub fn new(value: u8) -> Option<Self> {
        (value > 0 && usize::from(value) <= HISTORY_LIMIT).then_some(Self(value))
    }
    pub fn get(self) -> usize {
        usize::from(self.0)
    }
}
impl Default for HistoryLimit {
    fn default() -> Self {
        Self(HISTORY_LIMIT as u8)
    }
}
impl<'de> Deserialize<'de> for HistoryLimit {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(u8::deserialize(deserializer)?)
            .ok_or_else(|| serde::de::Error::custom("history limit must be between 1 and 20"))
    }
}
pub const MESSAGE_BYTES: usize = 8 * 1024 * 1024;
pub const PAGE_BYTES: usize = 12 * 1024 * 1024;
pub const PROCESS_LIMIT: usize = 50;
pub const PROCESS_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartDurability {
    Temporary,
    Confirmed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSummary {
    pub success: bool,
}
impl From<&Result<ToolOutput, String>> for ToolSummary {
    fn from(result: &Result<ToolOutput, String>) -> Self {
        Self {
            success: result.is_ok(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ToolProgressView {
    Preparing {
        preview: ash_core::ToolPreview,
    },
    Running {
        preview: ash_core::ToolPreview,
    },
    Finished {
        preview: ash_core::ToolPreview,
        result: ToolSummary,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PartContent {
    Received {
        input_ids: Vec<MessageId>,
    },
    Context {
        update: ContextUpdate,
    },
    Text {
        text: String,
    },
    Image {
        media_type: String,
        alt: Option<String>,
    },
    Reasoning {
        text: String,
        elapsed_seconds: u64,
        finished: bool,
    },
    Tool {
        call_id: ToolCallId,
        name: String,
        progress: ToolProgressView,
    },
    Summary {
        progress: SummaryProgress,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartView {
    pub id: PartId,
    pub position: u64,
    pub durability: PartDurability,
    pub body: PartContent,
}
impl PartView {
    pub fn new(part: &Part, durability: PartDurability, position: u64) -> Option<Self> {
        Some(Self {
            id: part.id,
            position,
            durability,
            body: PartContent::new(&part.body, durability)?,
        })
    }
}
impl PartContent {
    pub(crate) fn new(body: &PartBody, durability: PartDurability) -> Option<Self> {
        Some(match body {
            PartBody::ContextBaseline { .. }
            | PartBody::ResponseEnd { .. }
            | PartBody::ContinuationReset => return None,
            PartBody::Received { input_ids } => PartContent::Received {
                input_ids: input_ids.clone(),
            },
            PartBody::Context { update } => PartContent::Context {
                update: update.update.clone(),
            },
            PartBody::Text { text } => PartContent::Text { text: text.clone() },
            PartBody::Image {
                media_type, alt, ..
            } => PartContent::Image {
                media_type: media_type.clone(),
                alt: alt.clone(),
            },
            PartBody::Reasoning {
                text,
                elapsed_seconds,
            } => PartContent::Reasoning {
                text: text.clone(),
                elapsed_seconds: *elapsed_seconds,
                finished: durability == PartDurability::Confirmed,
            },
            PartBody::Summary { progress } => PartContent::Summary {
                progress: progress.clone(),
            },
            PartBody::Tool {
                call_id,
                name,
                preview,
                progress,
            } => PartContent::Tool {
                call_id: call_id.clone(),
                name: name.clone(),
                progress: match progress {
                    ToolProgress::Preparing { .. } => ToolProgressView::Preparing {
                        preview: preview.as_ref().clone(),
                    },
                    ToolProgress::Running { .. } => ToolProgressView::Running {
                        preview: preview.as_ref().clone(),
                    },
                    ToolProgress::Finished { result, .. } => ToolProgressView::Finished {
                        preview: preview.as_ref().clone(),
                        result: result.into(),
                    },
                },
            },
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserReceipt {
    pub part_id: PartId,
    pub position: u64,
    pub input_ids: Vec<MessageId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageOverview {
    pub user_receipts: Vec<UserReceipt>,
    pub outside: Vec<PartId>,
    pub process_count: u64,
    pub tool_count: u64,
    pub copy: Option<ProcessCursor>,
    pub has_output: bool,
    pub phase: MessagePhase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessagePhase {
    Working,
    Thinking,
    Compacting,
}

impl MessageOverview {
    pub(crate) fn from_parts<'a>(
        message: &Message,
        parts: impl DoubleEndedIterator<Item = (&'a Part, bool)>,
        confirmed_through: Option<PartId>,
    ) -> Self {
        let parts = parts
            .filter(|(part, _)| {
                !matches!(
                    part.body,
                    PartBody::ContextBaseline { .. }
                        | PartBody::ResponseEnd { .. }
                        | PartBody::ContinuationReset
                )
            })
            .collect::<Vec<_>>();
        let input = matches!(message.state, MessageState::Input { .. });
        let last = parts.last().map(|(part, _)| part.id);
        let outside: Vec<_> = parts
            .iter()
            .filter(|(part, active)| {
                input
                    || *active
                    || (Some(part.id) == last && matches!(part.body, PartBody::Text { .. }))
                    || matches!(
                        part.body,
                        PartBody::Summary {
                            progress: SummaryProgress::Failed { .. }
                                | SummaryProgress::Cancelled { .. }
                        }
                    )
            })
            .map(|(part, _)| part.id)
            .collect();
        let copy = parts
            .iter()
            .rev()
            .find_map(|(part, _)| match &part.body {
                PartBody::Text { text } => Some((part.id, !text.trim().is_empty())),
                _ => None,
            })
            .filter(|(_, nonempty)| *nonempty)
            .map(|(part_id, _)| ProcessCursor {
                session_id: message.session_id,
                message_id: message.id,
                part_id,
                confirmed_through,
            });
        let tool_count = parts
            .iter()
            .filter(|(part, _)| matches!(part.body, PartBody::Tool { .. }))
            .count() as u64;
        let phase = if message.kind() == ash_core::MessageKind::Compaction {
            MessagePhase::Compacting
        } else {
            parts
                .iter()
                .rev()
                .find_map(|(part, _)| match &part.body {
                    PartBody::Context { .. } | PartBody::Received { .. } => None,
                    PartBody::Text { text } | PartBody::Reasoning { text, .. }
                        if text.is_empty() =>
                    {
                        None
                    }
                    PartBody::Reasoning { .. } => Some(MessagePhase::Thinking),
                    PartBody::Summary {
                        progress: SummaryProgress::Running { .. },
                    } => Some(MessagePhase::Compacting),
                    _ => Some(MessagePhase::Working),
                })
                .unwrap_or(MessagePhase::Working)
        };
        Self {
            user_receipts: Vec::new(),
            process_count: (parts.len() - outside.len()) as u64,
            outside,
            tool_count,
            has_output: copy.is_some()
                || tool_count > 0
                || parts
                    .iter()
                    .any(|(part, _)| matches!(part.body, PartBody::Image { .. })),
            copy,
            phase,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageView {
    pub id: MessageId,
    pub session_id: SessionId,
    pub branch_id: BranchId,
    pub parent_id: Option<MessageId>,
    pub parts: Vec<PartView>,
    pub overview: MessageOverview,
    pub state: MessageState,
    pub reply_to: Option<MessageRef>,
    pub created_at: String,
}
impl MessageView {
    pub fn source(&self) -> Option<&MessageRef> {
        match &self.state {
            MessageState::Input { origin, .. } => origin.source(),
            _ => None,
        }
    }
    pub fn execution(&self) -> Option<&ash_core::MessageExecution> {
        match &self.state {
            MessageState::Assistant { execution } | MessageState::Compaction { execution } => {
                Some(execution)
            }
            MessageState::Input { .. } => None,
        }
    }
    pub fn usage(&self) -> ash_core::Usage {
        self.execution()
            .map_or_else(ash_core::Usage::default, ash_core::MessageExecution::usage)
    }
    pub fn is_running(&self) -> bool {
        self.execution()
            .is_some_and(ash_core::MessageExecution::is_running)
    }
    pub fn role(&self) -> ash_core::Role {
        match self.state {
            MessageState::Input { .. } => ash_core::Role::User,
            MessageState::Assistant { .. } => ash_core::Role::Assistant,
            MessageState::Compaction { .. } => ash_core::Role::System,
        }
    }
    pub fn kind(&self) -> ash_core::MessageKind {
        match self.state {
            MessageState::Compaction { .. } => ash_core::MessageKind::Compaction,
            _ => ash_core::MessageKind::Normal,
        }
    }
    pub fn queue_order(&self) -> Option<ash_core::QueueOrder> {
        match self.state {
            MessageState::Input { order, .. } => Some(order),
            _ => None,
        }
    }
    pub fn delivery(&self) -> Option<&ash_core::Delivery> {
        match &self.state {
            MessageState::Input { delivery, .. } => Some(delivery),
            _ => None,
        }
    }
    pub fn new(message: &Message) -> Self {
        let overview = MessageOverview::from_parts(
            message,
            message.parts.iter().map(|part| (part, false)),
            message
                .parts
                .iter()
                .rev()
                .find(|part| {
                    !matches!(
                        part.body,
                        PartBody::ContextBaseline { .. }
                            | PartBody::ResponseEnd { .. }
                            | PartBody::ContinuationReset
                    )
                })
                .map(|part| part.id),
        );
        Self::with_parts(
            message,
            message
                .parts
                .iter()
                .enumerate()
                .filter(|(_, part)| overview.outside.contains(&part.id))
                .filter_map(|(position, part)| {
                    PartView::new(part, PartDurability::Confirmed, position as u64)
                })
                .collect(),
            overview,
        )
    }
    pub(crate) fn with_parts(
        message: &Message,
        parts: Vec<PartView>,
        overview: MessageOverview,
    ) -> Self {
        Self {
            id: message.id,
            session_id: message.session_id,
            branch_id: message.branch_id,
            parent_id: message.parent_id,
            parts,
            overview,
            state: message.state.clone(),
            reply_to: message.reply_to.clone(),
            created_at: message.created_at.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryPosition {
    Latest,
    Before { message_id: MessageId },
    Anchor { message_id: MessageId },
    After { message_id: MessageId },
}
#[derive(Debug, Clone, Serialize)]
pub struct HistoryPage {
    pub start_depth: u64,
    pub branch_id: BranchId,
    pub path_head: Option<MessageId>,
    pub messages: Vec<Arc<MessageView>>,
    pub before: Option<MessageId>,
    pub after: Option<MessageId>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryRange {
    pub start_depth: u64,
    pub range_id: String,
    pub branch_id: BranchId,
    pub path_head: Option<MessageId>,
    pub message_ids: Vec<MessageId>,
    pub before: Option<MessageId>,
    pub after: Option<MessageId>,
}

/// A process cursor belongs to one message and the confirmed prefix at the time of the read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessCursor {
    pub session_id: SessionId,
    pub message_id: MessageId,
    pub part_id: PartId,
    pub confirmed_through: Option<PartId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProcessPosition {
    Latest,
    Before { cursor: ProcessCursor },
    Anchor { cursor: ProcessCursor },
    After { cursor: ProcessCursor },
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcessRange {
    pub range_id: String,
    pub session_id: SessionId,
    pub message_id: MessageId,
    /// A half-open range of positions, including private gaps between public parts.
    pub start: u64,
    pub end: u64,
    pub before: Option<ProcessCursor>,
    pub after: Option<ProcessCursor>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcessPage {
    pub range: ProcessRange,
    pub parts: Vec<PartView>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PartMetadata {
    pub id: PartId,
    pub position: u64,
    pub bytes: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct QueuePage {
    pub branch_id: BranchId,
    pub after: Option<ash_core::QueueOrder>,
    pub messages: Vec<Arc<MessageView>>,
    pub next: Option<ash_core::QueueOrder>,
}
#[derive(Debug, Clone, Serialize)]
pub struct CommunicationPreview {
    pub id: MessageId,
    pub session_id: SessionId,
    pub source: MessageRef,
    pub delivery: ash_core::Delivery,
    pub created_at: String,
    pub text: String,
}
#[derive(Debug, Clone, Serialize)]
pub struct CommunicationPage {
    pub entries: Vec<CommunicationPreview>,
    pub before: Option<MessageId>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReadRequest {
    Process {
        session_id: SessionId,
        message_id: MessageId,
        position: ProcessPosition,
    },
    History {
        branch_id: BranchId,
        position: HistoryPosition,
        #[serde(default)]
        limit: HistoryLimit,
    },
    Queue {
        branch_id: BranchId,
        after: Option<ash_core::QueueOrder>,
    },
    Communications {
        before: Option<MessageId>,
    },
    Message {
        session_id: SessionId,
        message_id: MessageId,
    },
}
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReadPage {
    Process {
        page: ProcessPage,
    },
    History {
        range: HistoryRange,
        messages: Vec<Arc<MessageView>>,
    },
    Queue {
        range_id: String,
        page: QueuePage,
    },
    Communications {
        page: CommunicationPage,
    },
    Message {
        range_id: String,
        message: Arc<MessageView>,
    },
    Error {
        error: ReadError,
    },
}
#[derive(Debug, Clone, Serialize)]
pub struct ReadError {
    pub kind: ash_core::AppError,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Utf16Units(pub u64);
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PartOperation {
    Insert {
        part: PartView,
    },
    Replace {
        part: PartView,
    },
    Append {
        part_id: PartId,
        offset: Utf16Units,
        text: String,
    },
    StartTool {
        part_id: PartId,
        preview: ash_core::ToolPreview,
    },
    FinishTool {
        preview: ash_core::ToolPreview,
        part_id: PartId,
        result: ToolSummary,
    },
    FinishReasoning {
        part_id: PartId,
        elapsed_seconds: u64,
    },
    Confirm {
        part_ids: Vec<PartId>,
    },
    Remove {
        part_ids: Vec<PartId>,
    },
}
#[derive(Debug, Clone, Serialize)]
pub struct MessageUpdate {
    pub session_id: SessionId,
    pub message_id: MessageId,
    pub state: Option<MessageState>,
    pub overview: Option<MessageOverview>,
    /// Baselines for newly requested parts; operations apply only to previously loaded parts.
    pub parts: Vec<PartView>,
    pub operations: Vec<PartOperation>,
}
impl PartOperation {
    pub(crate) fn single_part(&self) -> Option<(PartId, Option<u64>)> {
        match self {
            Self::Insert { part } | Self::Replace { part } => Some((part.id, Some(part.position))),
            Self::Append { part_id, .. }
            | Self::StartTool { part_id, .. }
            | Self::FinishTool { part_id, .. }
            | Self::FinishReasoning { part_id, .. } => Some((*part_id, None)),
            Self::Confirm { .. } | Self::Remove { .. } => None,
        }
    }
}
impl HistoryPage {
    pub(crate) fn range(&self) -> HistoryRange {
        HistoryRange {
            start_depth: self.start_depth,
            range_id: uuid::Uuid::new_v4().to_string(),
            branch_id: self.branch_id,
            path_head: self.path_head,
            message_ids: self.messages.iter().map(|message| message.id).collect(),
            before: self.before,
            after: self.after,
        }
    }
}

#[derive(Debug, Clone)]
pub enum ToolResultResponse {
    NotReady,
    Available {
        part_id: PartId,
        durability: PartDurability,
        content: Arc<Result<ToolOutput, String>>,
    },
}

#[derive(Debug, Clone)]
pub struct Attachment {
    pub media_type: String,
    pub data: Arc<[u8]>,
}
pub(crate) fn images(body: &PartBody) -> impl Iterator<Item = (&str, &Arc<[u8]>)> {
    let (image, output) = match body {
        PartBody::Image {
            media_type, data, ..
        } => (Some((media_type.as_str(), data)), None),
        PartBody::Tool {
            progress: ToolProgress::Finished {
                result: Ok(output), ..
            },
            ..
        } => (None, Some(output)),
        _ => (None, None),
    };
    image
        .into_iter()
        .chain(output.into_iter().flat_map(|output| {
            output
                .attachments
                .iter()
                .filter_map(|content| match content {
                    ash_core::Content::Image { media_type, data } => {
                        Some((media_type.as_str(), data))
                    }
                    ash_core::Content::Text(_) => None,
                })
        }))
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolInputResponse {
    NotReady,
    Available {
        part_id: PartId,
        durability: PartDurability,
        content: serde_json::Value,
    },
}
