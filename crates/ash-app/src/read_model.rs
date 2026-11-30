//! Public Turn/Item read facts. Provider state and image bytes are never included.
use ash_core::{
    BranchId, ItemId, MessageSource, ProjectId, QueueOrder, Reference, SessionId, ToolCallId,
    ToolResource, Turn, TurnCursor, TurnId, TurnState,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

pub const HISTORY_LIMIT: usize = 20;
pub const ITEM_LIMIT: usize = 50;
pub const MESSAGE_TEXT_BYTES: usize = 16 * 1024;
pub const MESSAGE_CONTENT_LIMIT: usize = 64;
pub const REFERENCE_ITEMS_LIMIT: usize = 32;
pub const DETAIL_BYTES: usize = 8 * 1024 * 1024;
pub const PAGE_BYTES: usize = 256 * 1024;
pub const PREVIEW_CHARS: usize = 512;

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
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::new(u8::deserialize(d)?)
            .ok_or_else(|| serde::de::Error::custom("history limit must be between 1 and 20"))
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemDurability {
    Temporary,
    Confirmed,
}
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatsCoverage {
    Complete,
    Loaded,
}
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnStats {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub tool_calls: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub edited_files: Option<u64>,
    pub coverage: StatsCoverage,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnView {
    pub id: TurnId,
    pub session_id: SessionId,
    pub branch_id: BranchId,
    pub created_at: String,
    pub state: TurnState,
    pub has_output: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<TurnStats>,
}
impl TurnView {
    pub fn new(turn: &Turn, has_output: bool) -> Self {
        Self {
            id: turn.id,
            session_id: turn.session_id,
            branch_id: turn.branch_id,
            created_at: turn.created_at.clone(),
            state: turn.state.clone(),
            has_output,
            stats: None,
        }
    }
    pub fn is_running(&self) -> bool {
        matches!(self.state, TurnState::Running { .. })
    }
}

/// Keep completed live publication and the SQLite history projection on the same whitespace rule.
pub(crate) const COPY_WHITESPACE: &str = "\t\n\u{b}\u{c}\r \u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";

pub(crate) fn confirmed_copy_item(items: &[ash_core::Item]) -> Option<ItemId> {
    use ash_core::{ItemBody, MessageContent};
    let (id, text) = items.iter().rev().find_map(|item| match &item.body {
        ItemBody::Message {
            source: MessageSource::Assistant,
            content,
            ..
        } => content.iter().rev().find_map(|part| match part {
            MessageContent::Text { text } => Some((item.id, text)),
            MessageContent::Image { .. } => None,
        }),
        _ => None,
    })?;
    (!text
        .trim_matches(|c| COPY_WHITESPACE.contains(c))
        .is_empty())
    .then_some(id)
}

/// A path is normalized lexically within its execution workspace; no filesystem lookup is made.
fn normalized_path(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(result.components().next_back(), Some(Component::Normal(_))) =>
            {
                result.pop();
            }
            Component::ParentDir if result.has_root() => {}
            other => result.push(other.as_os_str()),
        }
    }
    result
}
/// Shared accumulator for SQL and live facts. Missing successful edit/write metadata is unknown.
pub(crate) struct StatsAccumulator {
    workspace_id: ProjectId,
    workspace_root: PathBuf,
    files: HashSet<(ProjectId, PathBuf)>,
    unknown: bool,
    calls: u64,
}
impl StatsAccumulator {
    pub fn new(workspace_id: ProjectId, workspace_root: &Path) -> Self {
        Self {
            workspace_id,
            workspace_root: workspace_root.to_path_buf(),
            files: HashSet::new(),
            unknown: false,
            calls: 0,
        }
    }
    pub fn tool(&mut self, name: &str, resource: Option<&ToolResource>, success: bool) {
        self.calls += 1;
        if !success || !matches!(name, "edit" | "write") {
            return;
        }
        let path = match (name, resource) {
            ("edit", Some(ToolResource::Edit { path }))
            | (
                "write",
                Some(ToolResource::File {
                    path, read: false, ..
                }),
            ) if !path.is_empty() && path.len() <= 4096 => Some(path),
            _ => None,
        };
        if let Some(path) = path {
            self.files.insert((
                self.workspace_id,
                normalized_path(&self.workspace_root.join(path)),
            ));
        } else {
            self.unknown = true;
        }
    }
    pub fn confirmed_item(&mut self, item: &ash_core::Item) {
        if let ash_core::ItemBody::Tool {
            name,
            preview,
            progress,
            ..
        } = &item.body
        {
            self.tool(
                name,
                preview.resource.as_ref(),
                matches!(
                    progress,
                    ash_core::ToolProgress::Finished { result: Ok(_), .. }
                ),
            );
        }
    }
    pub fn snapshot(&self, coverage: StatsCoverage) -> TurnStats {
        TurnStats {
            tool_calls: self.calls,
            edited_files: (!self.unknown).then_some(self.files.len() as u64),
            coverage,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReferencePreview {
    Turn {
        target: ash_core::TurnRef,
    },
    Item {
        target: ash_core::ItemRef,
    },
    Slice {
        session_id: SessionId,
        cursor: TurnCursor,
    },
    Selection {
        session_id: SessionId,
        items: Vec<ItemId>,
        truncated: bool,
    },
    Invocation {
        target: ash_core::InvocationRef,
    },
}
impl ReferencePreview {
    pub(crate) fn truncated(&self) -> bool {
        matches!(
            self,
            Self::Selection {
                truncated: true,
                ..
            }
        )
    }
}
impl From<&Reference> for ReferencePreview {
    fn from(reference: &Reference) -> Self {
        match reference {
            Reference::Turn { target } => Self::Turn {
                target: target.clone(),
            },
            Reference::Item { target } => Self::Item {
                target: target.clone(),
            },
            Reference::Slice { session_id, cursor } => Self::Slice {
                session_id: *session_id,
                cursor: *cursor,
            },
            Reference::Selection { session_id, items } => Self::Selection {
                session_id: *session_id,
                items: items.iter().take(REFERENCE_ITEMS_LIMIT).copied().collect(),
                truncated: items.len() > REFERENCE_ITEMS_LIMIT,
            },
            Reference::Invocation { target } => Self::Invocation {
                target: target.clone(),
            },
        }
    }
}
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StopReasonPreview {
    EndTurn,
    MaxTokens,
    Other { text: String, truncated: bool },
}
fn preview_string(text: &str) -> (String, bool) {
    let mut chars = text.chars();
    let preview = chars.by_ref().take(PREVIEW_CHARS).collect();
    (preview, chars.next().is_some())
}
impl From<&ash_core::StopReason> for StopReasonPreview {
    fn from(reason: &ash_core::StopReason) -> Self {
        match reason {
            ash_core::StopReason::EndTurn => Self::EndTurn,
            ash_core::StopReason::MaxTokens => Self::MaxTokens,
            ash_core::StopReason::Other(text) => {
                let (text, truncated) = preview_string(text);
                Self::Other { text, truncated }
            }
        }
    }
}
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnResultPreview {
    Yielded,
    Stopped { reason: StopReasonPreview },
    Cancelled,
    Interrupted,
    Truncated,
    Failed { text: String, truncated: bool },
}
impl From<&ash_core::TurnResult> for TurnResultPreview {
    fn from(result: &ash_core::TurnResult) -> Self {
        match result {
            ash_core::TurnResult::Yielded => Self::Yielded,
            ash_core::TurnResult::Stopped(reason) => Self::Stopped {
                reason: reason.into(),
            },
            ash_core::TurnResult::Cancelled => Self::Cancelled,
            ash_core::TurnResult::Interrupted => Self::Interrupted,
            ash_core::TurnResult::Truncated => Self::Truncated,
            ash_core::TurnResult::Failed(text) => {
                let (preview, truncated) = preview_string(text);
                Self::Failed {
                    text: preview,
                    truncated,
                }
            }
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageSourcePreview {
    Assistant,
    User,
    Goal {
        revision: u64,
    },
    ScheduledTask {
        schedule_id: uuid::Uuid,
        scheduled_at: i64,
    },
    Channel {
        channel_id: String,
        sender: String,
    },
    Agent {
        source: ReferencePreview,
    },
    AgentFinished {
        execution: ash_core::TurnRef,
        result: TurnResultPreview,
    },
    RequestCancelled {
        request: ReferencePreview,
    },
}
impl MessageSourcePreview {
    pub(crate) fn truncated(&self) -> bool {
        match self {
            Self::Agent { source } | Self::RequestCancelled { request: source } => {
                source.truncated()
            }
            Self::AgentFinished {
                result:
                    TurnResultPreview::Failed { truncated, .. }
                    | TurnResultPreview::Stopped {
                        reason: StopReasonPreview::Other { truncated, .. },
                    },
                ..
            } => *truncated,
            Self::Channel { .. } => true,
            _ => false,
        }
    }
}
impl From<&MessageSource> for MessageSourcePreview {
    fn from(source: &MessageSource) -> Self {
        let bounded = |value: &str| value.chars().take(PREVIEW_CHARS).collect();
        match source {
            MessageSource::Assistant => Self::Assistant,
            MessageSource::User => Self::User,
            MessageSource::Goal { revision } => Self::Goal {
                revision: *revision,
            },
            MessageSource::ScheduledTask {
                schedule_id,
                scheduled_at,
            } => Self::ScheduledTask {
                schedule_id: *schedule_id,
                scheduled_at: *scheduled_at,
            },
            MessageSource::Channel { channel_id, sender } => Self::Channel {
                channel_id: bounded(channel_id),
                sender: bounded(sender),
            },
            MessageSource::Agent { source } => Self::Agent {
                source: source.into(),
            },
            MessageSource::AgentFinished { execution, result } => Self::AgentFinished {
                execution: execution.clone(),
                result: result.into(),
            },
            MessageSource::RequestCancelled { request } => Self::RequestCancelled {
                request: request.into(),
            },
        }
    }
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageContentView {
    Text {
        text: String,
        truncated: bool,
    },
    Image {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        content_index: u64,
        media_type: String,
        alt: Option<String>,
    },
}
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemPhase {
    Preparing,
    Running,
    Finished,
    Failed,
    Cancelled,
}
impl ItemPhase {
    pub(crate) fn tool(progress: &ash_core::ToolProgress) -> Self {
        match progress {
            ash_core::ToolProgress::Preparing { .. } => Self::Preparing,
            ash_core::ToolProgress::Running { .. } => Self::Running,
            ash_core::ToolProgress::Finished { result: Ok(_), .. } => Self::Finished,
            ash_core::ToolProgress::Finished { result: Err(_), .. } => Self::Failed,
        }
    }

    pub(crate) fn summary(progress: &ash_core::ItemSummary) -> Self {
        match progress {
            ash_core::ItemSummary::Running { .. } => Self::Running,
            ash_core::ItemSummary::Finished { .. } => Self::Finished,
            ash_core::ItemSummary::Failed { .. } => Self::Failed,
            ash_core::ItemSummary::Cancelled { .. } => Self::Cancelled,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemPreview {
    Message {
        source: MessageSourcePreview,
        content: Vec<MessageContentView>,
        submission: Option<ash_core::Submission>,
        reply_to: Option<ReferencePreview>,
        has_detail: bool,
    },
    Reasoning {
        text: String,
        elapsed_seconds: u64,
        finished: bool,
    },
    Tool {
        call_id: ToolCallId,
        name: String,
        phase: ItemPhase,
        description: String,
        resource: Option<ToolResource>,
        waiting_for_agent: bool,
    },
    Context {
        text: String,
    },
    Summary {
        phase: ItemPhase,
        text: String,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemOverview {
    pub id: ItemId,
    pub turn_id: TurnId,
    pub position: u64,
    pub durability: ItemDurability,
    pub body: ItemPreview,
}
impl ItemOverview {
    /// Projects only public, bounded facts. The budget is shared across the whole response.
    pub(crate) fn new(
        item: &ash_core::Item,
        durability: ItemDurability,
        budget: &mut usize,
    ) -> Option<Self> {
        use ash_core::{ItemBody, ItemSummary, MessageContent};
        let bounded = |value: &str| value.chars().take(PREVIEW_CHARS).collect::<String>();
        let body = match &item.body {
            ItemBody::Message {
                source,
                content,
                submission,
                reply_to,
            } => {
                let mut has_detail = content.len() > MESSAGE_CONTENT_LIMIT;
                let source_preview = MessageSourcePreview::from(source);
                let reply_preview = reply_to.as_ref().map(ReferencePreview::from);
                has_detail |= source_preview.truncated()
                    || reply_preview
                        .as_ref()
                        .is_some_and(ReferencePreview::truncated);
                let content = content
                    .iter()
                    .take(MESSAGE_CONTENT_LIMIT)
                    .enumerate()
                    .map(|(index, value)| match value {
                        MessageContent::Text { text } => {
                            let mut end = text.len().min((*budget).min(MESSAGE_TEXT_BYTES));
                            while !text.is_char_boundary(end) {
                                end -= 1;
                            }
                            *budget -= end;
                            let truncated = end < text.len();
                            has_detail |= truncated;
                            MessageContentView::Text {
                                text: text[..end].to_owned(),
                                truncated,
                            }
                        }
                        MessageContent::Image {
                            media_type, alt, ..
                        } => {
                            has_detail = true;
                            MessageContentView::Image {
                                content_index: index as u64,
                                media_type: bounded(media_type),
                                alt: alt.as_deref().map(bounded),
                            }
                        }
                    })
                    .collect();
                ItemPreview::Message {
                    source: source_preview,
                    content,
                    submission: submission.clone(),
                    reply_to: reply_preview,
                    has_detail,
                }
            }
            ItemBody::Reasoning {
                text,
                elapsed_seconds,
            } => ItemPreview::Reasoning {
                text: bounded(text),
                elapsed_seconds: *elapsed_seconds,
                finished: durability == ItemDurability::Confirmed,
            },
            ItemBody::Tool {
                call_id,
                name,
                preview,
                progress,
            } => {
                let phase = ItemPhase::tool(progress);
                ItemPreview::Tool {
                    call_id: call_id.clone(),
                    name: bounded(name),
                    phase,
                    description: preview
                        .description
                        .chars()
                        .take(crate::preview::PREVIEW_CHARS)
                        .collect(),
                    resource: preview.clone().bounded().resource,
                    waiting_for_agent: preview.waiting_for_agent && phase == ItemPhase::Running,
                }
            }
            ItemBody::Context { update } => ItemPreview::Context {
                text: bounded(&update.text),
            },
            ItemBody::Summary { progress } => {
                let text = match progress {
                    ItemSummary::Finished { text, .. } => text.as_str(),
                    ItemSummary::Failed { error, .. } => error.as_str(),
                    _ => "",
                };
                let phase = ItemPhase::summary(progress);
                ItemPreview::Summary {
                    phase,
                    text: bounded(text),
                }
            }
            ItemBody::ContextBaseline { .. }
            | ItemBody::ResponseEnd { .. }
            | ItemBody::ContinuationReset => return None,
        };
        Some(Self {
            id: item.id,
            turn_id: item.turn_id,
            position: item.position,
            durability,
            body,
        })
    }
}

/// Detail is a filtered public representation, never the core Item containing provider state.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemDetailBody {
    Message {
        source: MessageSource,
        content: Vec<MessageContentView>,
        submission: Option<ash_core::Submission>,
        reply_to: Option<Reference>,
    },
    Reasoning {
        text: String,
        elapsed_seconds: u64,
    },
    Tool {
        call_id: ToolCallId,
        name: String,
        input: Option<serde_json::Value>,
        result: Option<serde_json::Value>,
    },
    Context {
        update: ash_core::ContextUpdate,
    },
    Summary {
        progress: ash_core::ItemSummary,
    },
}
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ItemDetail {
    pub id: ItemId,
    pub turn_id: TurnId,
    pub position: u64,
    pub durability: ItemDurability,
    pub body: ItemDetailBody,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryPosition {
    Latest,
    Before {
        #[cfg_attr(feature = "typescript", ts(type = "string"))]
        turn_id: TurnId,
    },
    Anchor {
        #[cfg_attr(feature = "typescript", ts(type = "string"))]
        turn_id: TurnId,
    },
    After {
        #[cfg_attr(feature = "typescript", ts(type = "string"))]
        turn_id: TurnId,
    },
}
#[derive(Debug, Clone, Serialize)]
pub struct TurnHistoryRange {
    pub range_id: String,
    pub branch_id: BranchId,
    pub visible_cursor: Option<TurnCursor>,
    /// Exact endpoint of each selected turn, in `turn_ids` order.
    pub visible_ends: Vec<Option<TurnCursor>>,
    /// Item containing the last visible assistant Text, provided that Text is not blank.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub copy_items: BTreeMap<TurnId, ItemId>,
    pub messages_complete: bool,
    pub turn_ids: Vec<TurnId>,
    pub before: Option<TurnId>,
    pub after: Option<TurnId>,
}
/// Metadata and a bounded first-item preview for the debug turn index.
#[derive(Debug, Clone, Serialize)]
pub struct DebugTurn {
    pub turn: Arc<TurnView>,
    pub stats: TurnStats,
    pub visible_end: Option<TurnCursor>,
    pub item_count: u64,
    pub input: Option<ItemOverview>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DebugTurnPage {
    pub branch_id: Option<BranchId>,
    pub turns: Vec<DebugTurn>,
    pub before: Option<TurnId>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TurnHistoryPage {
    pub range: TurnHistoryRange,
    pub turns: Vec<Arc<TurnView>>,
    pub items: Vec<ItemOverview>,
}
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemCursor {
    #[cfg_attr(feature = "typescript", ts(type = "string"))]
    pub turn_id: TurnId,
    #[cfg_attr(feature = "typescript", ts(type = "string"))]
    pub item_id: ItemId,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub position: u64,
}
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ItemPosition {
    Latest,
    Before { cursor: ItemCursor },
    Anchor { cursor: ItemCursor },
    After { cursor: ItemCursor },
}
#[derive(Debug, Clone, Serialize)]
pub struct ItemRange {
    pub range_id: String,
    pub session_id: SessionId,
    pub turn_id: TurnId,
    pub start: u64,
    pub end: u64,
    pub before: Option<ItemCursor>,
    pub after: Option<ItemCursor>,
}
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemGroup {
    pub start: ItemCursor,
    pub end: ItemCursor,
}
#[derive(Debug, Clone, Serialize)]
pub struct TimelineRange {
    pub range_id: String,
    pub session_id: SessionId,
    pub turn_id: TurnId,
    pub start: u64,
    pub end: u64,
    pub before: Option<ItemCursor>,
    pub after: Option<ItemCursor>,
}
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimelineRow {
    Item {
        item: ItemOverview,
    },
    Group {
        start: ItemCursor,
        end: ItemCursor,
        item_count: u64,
        stats: TurnStats,
        active: bool,
        failed: bool,
    },
}
#[derive(Debug, Clone, Serialize)]
pub struct TimelinePage {
    pub range: TimelineRange,
    pub rows: Vec<TimelineRow>,
}
#[derive(Debug, Clone, Serialize)]
pub struct ItemPage {
    pub range: ItemRange,
    pub items: Vec<ItemOverview>,
}
#[derive(Debug, Clone, Serialize)]
pub struct QueuePage {
    pub branch_id: BranchId,
    pub after: Option<QueueOrder>,
    pub turns: Vec<Arc<TurnView>>,
    pub items: Vec<ItemOverview>,
    pub next: Option<QueueOrder>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReadRequest {
    DebugTurns {
        session_id: SessionId,
        branch_id: Option<BranchId>,
        before: Option<TurnId>,
    },
    DebugItems {
        session_id: SessionId,
        branch_id: Option<BranchId>,
        turn_id: TurnId,
        position: ItemPosition,
    },
    DebugItemDetail {
        session_id: SessionId,
        branch_id: Option<BranchId>,
        item_id: ItemId,
    },
    History {
        branch_id: BranchId,
        position: HistoryPosition,
        #[serde(default)]
        limit: HistoryLimit,
    },
    Timeline {
        session_id: SessionId,
        turn_id: TurnId,
        position: ItemPosition,
    },
    GroupItems {
        session_id: SessionId,
        turn_id: TurnId,
        group: ItemGroup,
        position: ItemPosition,
    },
    ItemDetail {
        session_id: SessionId,
        item_id: ItemId,
    },
    Queue {
        branch_id: BranchId,
        after: Option<QueueOrder>,
    },
}
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReadPage {
    DebugTurns {
        page: DebugTurnPage,
    },
    DebugItems {
        page: ItemPage,
    },
    DebugItemDetail {
        detail: ItemDetail,
    },
    History {
        page: TurnHistoryPage,
    },
    Timeline {
        page: TimelinePage,
    },
    Items {
        page: ItemPage,
    },
    ItemDetail {
        range_id: String,
        detail: ItemDetail,
    },
    Queue {
        range_id: String,
        page: QueuePage,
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
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemDetailOperation {
    TextAppend {
        content_index: u64,
        utf16_offset: u64,
        text: String,
    },
    ReasoningAppend {
        utf16_offset: u64,
        text: String,
    },
    Replace {
        detail: Box<ItemDetail>,
    },
}
#[derive(Debug, Clone, Serialize)]
pub struct TurnUpdate {
    pub session_id: SessionId,
    pub turn_id: TurnId,
    pub state: Option<TurnState>,
    pub has_output: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<TurnStats>,
    /// Set only at live completion for the full, confirmed execution.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copy_item_id: Option<ItemId>,
}
#[derive(Debug, Clone, Serialize)]
pub struct ItemUpdate {
    pub session_id: SessionId,
    pub turn_id: TurnId,
    pub item: ItemOverview,
}
#[derive(Debug, Clone)]
pub struct Attachment {
    pub media_type: String,
    pub data: Arc<[u8]>,
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn flat_items_read_request_is_rejected() {
        let request = serde_json::json!({
            "kind": "items",
            "session_id": SessionId::new(),
            "turn_id": TurnId::new(),
            "position": { "kind": "latest" },
        });
        assert!(serde_json::from_value::<ReadRequest>(request).is_err());
    }
    #[test]
    fn tool_overview_exposes_only_bounded_preview_not_input_or_result() {
        let item = ash_core::Item {
            id: ItemId::new(),
            session_id: SessionId::new(),
            turn_id: TurnId::new(),
            position: 0,
            body: ash_core::ItemBody::Tool {
                call_id: ash_core::ToolCallId::new(),
                name: "bash".into(),
                preview: Box::new(ash_core::ToolPreview {
                    description: "中".repeat(200),
                    ..Default::default()
                }),
                progress: ash_core::ToolProgress::Finished {
                    input: serde_json::json!({"secret_input": "hidden"}),
                    result: Ok(ash_core::ToolOutput::with_attachments(
                        "secret_output",
                        vec![],
                    )),
                },
            },
            provider: None,
        };
        let view = ItemOverview::new(&item, ItemDurability::Confirmed, &mut 0).unwrap();
        assert!(
            matches!(&view.body, ItemPreview::Tool { description, .. } if description == &"中".repeat(160))
        );
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains("secret_input"));
        assert!(!json.contains("secret_output"));
    }
    #[test]
    fn selection_previews_are_bounded_and_explicitly_distinguish_incomplete_references() {
        let session_id = SessionId::new();
        let items = (0..40).map(|_| ItemId::new()).collect::<Vec<_>>();
        let reference = Reference::Selection {
            session_id,
            items: items.clone(),
        };
        assert!(
            matches!(ReferencePreview::from(&reference), ReferencePreview::Selection { items: preview, truncated: true, .. } if preview == items[..REFERENCE_ITEMS_LIMIT])
        );
        let exact = Reference::Selection {
            session_id,
            items: items[..REFERENCE_ITEMS_LIMIT].to_vec(),
        };
        assert!(matches!(
            ReferencePreview::from(&exact),
            ReferencePreview::Selection {
                truncated: false,
                ..
            }
        ));
    }
    #[test]
    fn statistics_deduplicate_lexically_and_report_missing_resources() {
        let mut stats = StatsAccumulator::new(ProjectId::new(), Path::new("/workspace"));
        let path = |path: &str| ToolResource::Edit { path: path.into() };
        stats.tool("edit", Some(&path("src/./a")), true);
        stats.tool("edit", Some(&path("src/b/../a")), true);
        stats.tool("edit", Some(&path("/workspace/src/a")), true);
        stats.tool("edit", None, false);
        assert_eq!(
            stats.snapshot(StatsCoverage::Complete),
            TurnStats {
                tool_calls: 4,
                edited_files: Some(1),
                coverage: StatsCoverage::Complete
            }
        );
        let mut stats = StatsAccumulator::new(ProjectId::new(), Path::new("/workspace"));
        stats.tool("write", None, true);
        assert_eq!(stats.snapshot(StatsCoverage::Loaded).edited_files, None);
    }
}
