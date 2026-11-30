//! Public Turn and Item wire projections.
use super::{InputMode, ToolResource, TurnCursor, TurnResult};
pub use ash_app::{
    ItemDurability, ItemPhase, MessageContentView, StatsCoverage, StopReasonPreview,
    TurnResultPreview, TurnStats,
};
use ash_core as core;
use serde::Serialize;
use ts_rs::TS;

#[derive(Clone, Serialize, TS)]
pub struct ItemRef {
    pub session_id: String,
    pub item_id: String,
    #[ts(type = "number | null")]
    pub content_index: Option<u64>,
}
impl From<&core::ItemRef> for ItemRef {
    fn from(value: &core::ItemRef) -> Self {
        Self {
            session_id: value.session_id.to_string(),
            item_id: value.item_id.to_string(),
            content_index: value.content_index,
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct TurnRef {
    pub session_id: String,
    pub turn_id: String,
}
impl From<&core::TurnRef> for TurnRef {
    fn from(value: &core::TurnRef) -> Self {
        Self {
            session_id: value.session_id.to_string(),
            turn_id: value.turn_id.to_string(),
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct InvocationRef {
    pub session_id: String,
    pub turn_id: String,
    pub tool_item_id: String,
}
impl From<&core::InvocationRef> for InvocationRef {
    fn from(value: &core::InvocationRef) -> Self {
        Self {
            session_id: value.session_id.to_string(),
            turn_id: value.turn_id.to_string(),
            tool_item_id: value.tool_item_id.to_string(),
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reference {
    Turn {
        target: TurnRef,
    },
    Item {
        target: ItemRef,
    },
    Slice {
        session_id: String,
        cursor: TurnCursor,
    },
    Selection {
        session_id: String,
        items: Vec<String>,
    },
    Invocation {
        target: InvocationRef,
    },
}
impl From<&core::Reference> for Reference {
    fn from(value: &core::Reference) -> Self {
        match value {
            core::Reference::Turn { target } => Self::Turn {
                target: target.into(),
            },
            core::Reference::Item { target } => Self::Item {
                target: target.into(),
            },
            core::Reference::Slice { session_id, cursor } => Self::Slice {
                session_id: session_id.to_string(),
                cursor: (*cursor).into(),
            },
            core::Reference::Selection { session_id, items } => Self::Selection {
                session_id: session_id.to_string(),
                items: items.iter().map(ToString::to_string).collect(),
            },
            core::Reference::Invocation { target } => Self::Invocation {
                target: target.into(),
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageSource {
    Assistant,
    User,
    Goal {
        revision: String,
    },
    ScheduledTask {
        schedule_id: String,
        scheduled_at: String,
    },
    Channel {
        channel_id: String,
        sender: String,
    },
    Agent {
        source: Reference,
    },
    AgentFinished {
        execution: TurnRef,
        result: TurnResult,
    },
    RequestCancelled {
        request: Reference,
    },
}
impl From<&core::MessageSource> for MessageSource {
    fn from(value: &core::MessageSource) -> Self {
        match value {
            core::MessageSource::Assistant => Self::Assistant,
            core::MessageSource::User => Self::User,
            core::MessageSource::Goal { revision } => Self::Goal {
                revision: revision.to_string(),
            },
            core::MessageSource::ScheduledTask {
                schedule_id,
                scheduled_at,
            } => Self::ScheduledTask {
                schedule_id: schedule_id.to_string(),
                scheduled_at: scheduled_at.to_string(),
            },
            core::MessageSource::Channel { channel_id, sender } => Self::Channel {
                channel_id: channel_id.clone(),
                sender: sender.clone(),
            },
            core::MessageSource::Agent { source } => Self::Agent {
                source: source.into(),
            },
            core::MessageSource::AgentFinished { execution, result } => Self::AgentFinished {
                execution: execution.into(),
                result: result.into(),
            },
            core::MessageSource::RequestCancelled { request } => Self::RequestCancelled {
                request: request.into(),
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReferencePreview {
    Turn {
        target: TurnRef,
    },
    Item {
        target: ItemRef,
    },
    Slice {
        session_id: String,
        cursor: TurnCursor,
    },
    Selection {
        session_id: String,
        items: Vec<String>,
        truncated: bool,
    },
    Invocation {
        target: InvocationRef,
    },
}
impl From<&ash_app::ReferencePreview> for ReferencePreview {
    fn from(value: &ash_app::ReferencePreview) -> Self {
        match value {
            ash_app::ReferencePreview::Turn { target } => Self::Turn {
                target: target.into(),
            },
            ash_app::ReferencePreview::Item { target } => Self::Item {
                target: target.into(),
            },
            ash_app::ReferencePreview::Slice { session_id, cursor } => Self::Slice {
                session_id: session_id.to_string(),
                cursor: (*cursor).into(),
            },
            ash_app::ReferencePreview::Selection {
                session_id,
                items,
                truncated,
            } => Self::Selection {
                session_id: session_id.to_string(),
                items: items.iter().map(ToString::to_string).collect(),
                truncated: *truncated,
            },
            ash_app::ReferencePreview::Invocation { target } => Self::Invocation {
                target: target.into(),
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageSourcePreview {
    Assistant,
    User,
    Goal {
        revision: String,
    },
    ScheduledTask {
        schedule_id: String,
        scheduled_at: String,
    },
    Channel {
        channel_id: String,
        sender: String,
    },
    Agent {
        source: ReferencePreview,
    },
    AgentFinished {
        execution: TurnRef,
        result: TurnResultPreview,
    },
    RequestCancelled {
        request: ReferencePreview,
    },
}
impl From<&ash_app::MessageSourcePreview> for MessageSourcePreview {
    fn from(value: &ash_app::MessageSourcePreview) -> Self {
        match value {
            ash_app::MessageSourcePreview::Assistant => Self::Assistant,
            ash_app::MessageSourcePreview::User => Self::User,
            ash_app::MessageSourcePreview::Goal { revision } => Self::Goal {
                revision: revision.to_string(),
            },
            ash_app::MessageSourcePreview::ScheduledTask {
                schedule_id,
                scheduled_at,
            } => Self::ScheduledTask {
                schedule_id: schedule_id.to_string(),
                scheduled_at: scheduled_at.to_string(),
            },
            ash_app::MessageSourcePreview::Channel { channel_id, sender } => Self::Channel {
                channel_id: channel_id.clone(),
                sender: sender.clone(),
            },
            ash_app::MessageSourcePreview::Agent { source } => Self::Agent {
                source: source.into(),
            },
            ash_app::MessageSourcePreview::AgentFinished { execution, result } => {
                Self::AgentFinished {
                    execution: execution.into(),
                    result: result.clone(),
                }
            }
            ash_app::MessageSourcePreview::RequestCancelled { request } => Self::RequestCancelled {
                request: request.into(),
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct Submission {
    pub original_branch_id: String,
    pub original_mode: InputMode,
    pub queue_order: String,
    pub created_at: String,
}
impl From<&core::Submission> for Submission {
    fn from(value: &core::Submission) -> Self {
        Self {
            original_branch_id: value.original_branch_id.to_string(),
            original_mode: value.original_mode.into(),
            queue_order: value.queue_order.0.to_string(),
            created_at: value.created_at.clone(),
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemPreview {
    Message {
        source: MessageSourcePreview,
        content: Vec<MessageContentView>,
        submission: Option<Submission>,
        reply_to: Option<ReferencePreview>,
        has_detail: bool,
    },
    Reasoning {
        text: String,
        #[ts(type = "number")]
        elapsed_seconds: u64,
        finished: bool,
    },
    Tool {
        call_id: String,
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
impl From<&ash_app::ItemPreview> for ItemPreview {
    fn from(value: &ash_app::ItemPreview) -> Self {
        match value {
            ash_app::ItemPreview::Message {
                source,
                content,
                submission,
                reply_to,
                has_detail,
            } => Self::Message {
                source: source.into(),
                content: content.clone(),
                submission: submission.as_ref().map(Into::into),
                reply_to: reply_to.as_ref().map(Into::into),
                has_detail: *has_detail,
            },
            ash_app::ItemPreview::Reasoning {
                text,
                elapsed_seconds,
                finished,
            } => Self::Reasoning {
                text: text.clone(),
                elapsed_seconds: *elapsed_seconds,
                finished: *finished,
            },
            ash_app::ItemPreview::Tool {
                call_id,
                name,
                phase,
                description,
                resource,
                waiting_for_agent,
            } => Self::Tool {
                call_id: call_id.to_string(),
                name: name.clone(),
                phase: *phase,
                description: description.clone(),
                resource: resource.as_ref().map(ToolResource::from),
                waiting_for_agent: *waiting_for_agent,
            },
            ash_app::ItemPreview::Context { text } => Self::Context { text: text.clone() },
            ash_app::ItemPreview::Summary { phase, text } => Self::Summary {
                phase: *phase,
                text: text.clone(),
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct ItemOverview {
    pub id: String,
    pub turn_id: String,
    #[ts(type = "number")]
    pub position: u64,
    pub durability: ItemDurability,
    pub body: ItemPreview,
}
impl From<&ash_app::ItemOverview> for ItemOverview {
    fn from(value: &ash_app::ItemOverview) -> Self {
        Self {
            id: value.id.to_string(),
            turn_id: value.turn_id.to_string(),
            position: value.position,
            durability: value.durability,
            body: (&value.body).into(),
        }
    }
}

#[derive(Clone, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum TurnKind {
    Conversation,
    Compaction,
}
impl From<core::TurnKind> for TurnKind {
    fn from(value: core::TurnKind) -> Self {
        match value {
            core::TurnKind::Conversation => Self::Conversation,
            core::TurnKind::Compaction => Self::Compaction,
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnState {
    Pending {
        first_item: String,
    },
    Withdrawn {
        first_item: String,
        at: String,
    },
    Running {
        execution: TurnKind,
        parent: Option<TurnCursor>,
        started_at: String,
        usage: super::Usage,
        consumed_through: Option<String>,
    },
    Finished {
        execution: TurnKind,
        parent: Option<TurnCursor>,
        started_at: String,
        finished_at: String,
        result: TurnResult,
        usage: super::Usage,
        consumed_through: Option<String>,
    },
}
impl From<&core::TurnState> for TurnState {
    fn from(value: &core::TurnState) -> Self {
        match value {
            core::TurnState::Pending { first_item } => Self::Pending {
                first_item: first_item.to_string(),
            },
            core::TurnState::Withdrawn { first_item, at } => Self::Withdrawn {
                first_item: first_item.to_string(),
                at: at.clone(),
            },
            core::TurnState::Running {
                execution,
                parent,
                started_at,
                usage,
                consumed_through,
            } => Self::Running {
                execution: (*execution).into(),
                parent: parent.map(Into::into),
                started_at: started_at.clone(),
                usage: (*usage).into(),
                consumed_through: consumed_through.map(|id| id.to_string()),
            },
            core::TurnState::Finished {
                execution,
                parent,
                started_at,
                finished_at,
                result,
                usage,
                consumed_through,
            } => Self::Finished {
                execution: (*execution).into(),
                parent: parent.map(Into::into),
                started_at: started_at.clone(),
                finished_at: finished_at.clone(),
                result: result.into(),
                usage: (*usage).into(),
                consumed_through: consumed_through.map(|id| id.to_string()),
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct TurnView {
    pub id: String,
    pub session_id: String,
    pub branch_id: String,
    pub created_at: String,
    pub state: TurnState,
    pub has_output: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub stats: Option<TurnStats>,
}
impl From<&ash_app::TurnView> for TurnView {
    fn from(value: &ash_app::TurnView) -> Self {
        Self {
            id: value.id.to_string(),
            session_id: value.session_id.to_string(),
            branch_id: value.branch_id.to_string(),
            created_at: value.created_at.clone(),
            state: (&value.state).into(),
            has_output: value.has_output,
            stats: value.stats.clone(),
        }
    }
}

#[derive(Clone, Serialize, TS)]
pub struct TurnHistoryRange {
    pub range_id: String,
    pub branch_id: String,
    pub visible_cursor: Option<TurnCursor>,
    pub visible_ends: Vec<Option<TurnCursor>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "Partial<Record<string, string>>")]
    pub copy_items: Option<std::collections::BTreeMap<String, String>>,
    pub messages_complete: bool,
    pub turn_ids: Vec<String>,
    pub before: Option<String>,
    pub after: Option<String>,
}
impl From<&ash_app::TurnHistoryRange> for TurnHistoryRange {
    fn from(value: &ash_app::TurnHistoryRange) -> Self {
        Self {
            range_id: value.range_id.clone(),
            branch_id: value.branch_id.to_string(),
            visible_cursor: value.visible_cursor.map(Into::into),
            visible_ends: value
                .visible_ends
                .iter()
                .map(|cursor| cursor.map(Into::into))
                .collect(),
            copy_items: (!value.copy_items.is_empty()).then(|| {
                value
                    .copy_items
                    .iter()
                    .map(|(turn, item)| (turn.to_string(), item.to_string()))
                    .collect()
            }),
            messages_complete: value.messages_complete,
            turn_ids: value.turn_ids.iter().map(ToString::to_string).collect(),
            before: value.before.map(|id| id.to_string()),
            after: value.after.map(|id| id.to_string()),
        }
    }
}
pub type TimelineRange = ItemRange;
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimelineRow {
    Item {
        item: Box<ItemOverview>,
    },
    Group {
        start: ash_app::ItemCursor,
        end: ash_app::ItemCursor,
        #[ts(type = "number")]
        item_count: u64,
        stats: TurnStats,
        active: bool,
        failed: bool,
    },
}
impl From<&ash_app::TimelineRow> for TimelineRow {
    fn from(value: &ash_app::TimelineRow) -> Self {
        match value {
            ash_app::TimelineRow::Item { item } => Self::Item {
                item: Box::new(item.into()),
            },
            ash_app::TimelineRow::Group {
                start,
                end,
                item_count,
                stats,
                active,
                failed,
            } => Self::Group {
                start: *start,
                end: *end,
                item_count: *item_count,
                stats: stats.clone(),
                active: *active,
                failed: *failed,
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct TimelinePage {
    #[ts(type = "TimelineRange")]
    pub range: TimelineRange,
    pub rows: Vec<TimelineRow>,
}
impl From<&ash_app::TimelinePage> for TimelinePage {
    fn from(value: &ash_app::TimelinePage) -> Self {
        Self {
            range: (&value.range).into(),
            rows: value.rows.iter().map(Into::into).collect(),
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct ItemRange {
    pub range_id: String,
    pub session_id: String,
    pub turn_id: String,
    #[ts(type = "number")]
    pub start: u64,
    #[ts(type = "number")]
    pub end: u64,
    pub before: Option<ash_app::ItemCursor>,
    pub after: Option<ash_app::ItemCursor>,
}
impl From<&ash_app::ItemRange> for ItemRange {
    fn from(value: &ash_app::ItemRange) -> Self {
        Self {
            range_id: value.range_id.clone(),
            session_id: value.session_id.to_string(),
            turn_id: value.turn_id.to_string(),
            start: value.start,
            end: value.end,
            before: value.before,
            after: value.after,
        }
    }
}
impl From<&ash_app::TimelineRange> for ItemRange {
    fn from(value: &ash_app::TimelineRange) -> Self {
        Self {
            range_id: value.range_id.clone(),
            session_id: value.session_id.to_string(),
            turn_id: value.turn_id.to_string(),
            start: value.start,
            end: value.end,
            before: value.before,
            after: value.after,
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct TurnUpdate {
    pub session_id: String,
    pub turn_id: String,
    pub state: Option<TurnState>,
    pub has_output: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub stats: Option<TurnStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub copy_item_id: Option<String>,
}
impl From<&ash_app::TurnUpdate> for TurnUpdate {
    fn from(value: &ash_app::TurnUpdate) -> Self {
        Self {
            session_id: value.session_id.to_string(),
            turn_id: value.turn_id.to_string(),
            state: value.state.as_ref().map(Into::into),
            has_output: value.has_output,
            stats: value.stats.clone(),
            copy_item_id: value.copy_item_id.map(|id| id.to_string()),
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct ItemUpdate {
    pub session_id: String,
    pub turn_id: String,
    pub item: ItemOverview,
}
impl From<&ash_app::ItemUpdate> for ItemUpdate {
    fn from(value: &ash_app::ItemUpdate) -> Self {
        Self {
            session_id: value.session_id.to_string(),
            turn_id: value.turn_id.to_string(),
            item: (&value.item).into(),
        }
    }
}

#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemSummary {
    Running {
        started_at: String,
    },
    Finished {
        text: String,
        covered: TurnCursor,
        #[ts(type = "number")]
        elapsed_seconds: u64,
    },
    Failed {
        #[ts(type = "number")]
        elapsed_seconds: u64,
        error: String,
    },
    Cancelled {
        #[ts(type = "number")]
        elapsed_seconds: u64,
    },
}
impl From<&core::ItemSummary> for ItemSummary {
    fn from(value: &core::ItemSummary) -> Self {
        match value {
            core::ItemSummary::Running { started_at } => Self::Running {
                started_at: started_at.clone(),
            },
            core::ItemSummary::Finished {
                text,
                covered,
                elapsed_seconds,
            } => Self::Finished {
                text: text.clone(),
                covered: (*covered).into(),
                elapsed_seconds: *elapsed_seconds,
            },
            core::ItemSummary::Failed {
                elapsed_seconds,
                error,
            } => Self::Failed {
                elapsed_seconds: *elapsed_seconds,
                error: error.clone(),
            },
            core::ItemSummary::Cancelled { elapsed_seconds } => Self::Cancelled {
                elapsed_seconds: *elapsed_seconds,
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemDetailBody {
    Message {
        source: MessageSource,
        content: Vec<MessageContentView>,
        submission: Option<Submission>,
        reply_to: Option<Reference>,
    },
    Reasoning {
        text: String,
        #[ts(type = "number")]
        elapsed_seconds: u64,
    },
    Tool {
        call_id: String,
        name: String,
        #[ts(type = "Json | null")]
        input: Option<serde_json::Value>,
        #[ts(type = "Json | null")]
        result: Option<serde_json::Value>,
    },
    Context {
        update: super::ContextUpdate,
    },
    Summary {
        progress: ItemSummary,
    },
}
impl From<&ash_app::ItemDetailBody> for ItemDetailBody {
    fn from(value: &ash_app::ItemDetailBody) -> Self {
        match value {
            ash_app::ItemDetailBody::Message {
                source,
                content,
                submission,
                reply_to,
            } => Self::Message {
                source: source.into(),
                content: content.clone(),
                submission: submission.as_ref().map(Into::into),
                reply_to: reply_to.as_ref().map(Into::into),
            },
            ash_app::ItemDetailBody::Reasoning {
                text,
                elapsed_seconds,
            } => Self::Reasoning {
                text: text.clone(),
                elapsed_seconds: *elapsed_seconds,
            },
            ash_app::ItemDetailBody::Tool {
                call_id,
                name,
                input,
                result,
            } => Self::Tool {
                call_id: call_id.to_string(),
                name: name.clone(),
                input: input.clone(),
                result: result.clone(),
            },
            ash_app::ItemDetailBody::Context { update } => Self::Context {
                update: update.into(),
            },
            ash_app::ItemDetailBody::Summary { progress } => Self::Summary {
                progress: progress.into(),
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct ItemDetail {
    pub id: String,
    pub turn_id: String,
    #[ts(type = "number")]
    pub position: u64,
    pub durability: ItemDurability,
    pub body: ItemDetailBody,
}
impl From<&ash_app::ItemDetail> for ItemDetail {
    fn from(value: &ash_app::ItemDetail) -> Self {
        Self {
            id: value.id.to_string(),
            turn_id: value.turn_id.to_string(),
            position: value.position,
            durability: value.durability,
            body: (&value.body).into(),
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemDetailOperation {
    TextAppend {
        #[ts(type = "number")]
        content_index: u64,
        #[ts(type = "number")]
        utf16_offset: u64,
        text: String,
    },
    ReasoningAppend {
        #[ts(type = "number")]
        utf16_offset: u64,
        text: String,
    },
    Replace {
        detail: Box<ItemDetail>,
    },
}
impl From<&ash_app::ItemDetailOperation> for ItemDetailOperation {
    fn from(value: &ash_app::ItemDetailOperation) -> Self {
        match value {
            ash_app::ItemDetailOperation::TextAppend {
                content_index,
                utf16_offset,
                text,
            } => Self::TextAppend {
                content_index: *content_index,
                utf16_offset: *utf16_offset,
                text: text.clone(),
            },
            ash_app::ItemDetailOperation::ReasoningAppend { utf16_offset, text } => {
                Self::ReasoningAppend {
                    utf16_offset: *utf16_offset,
                    text: text.clone(),
                }
            }
            ash_app::ItemDetailOperation::Replace { detail } => Self::Replace {
                detail: Box::new(detail.as_ref().into()),
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct DebugTurn {
    pub turn: TurnView,
    pub stats: TurnStats,
    pub visible_end: Option<TurnCursor>,
    #[ts(type = "number")]
    pub item_count: u64,
    pub input: Option<ItemOverview>,
}
impl From<&ash_app::DebugTurn> for DebugTurn {
    fn from(value: &ash_app::DebugTurn) -> Self {
        Self {
            turn: value.turn.as_ref().into(),
            stats: value.stats.clone(),
            visible_end: value.visible_end.map(Into::into),
            item_count: value.item_count,
            input: value.input.as_ref().map(Into::into),
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct DebugTurnPage {
    pub branch_id: Option<String>,
    pub turns: Vec<DebugTurn>,
    pub before: Option<String>,
}
impl From<&ash_app::DebugTurnPage> for DebugTurnPage {
    fn from(value: &ash_app::DebugTurnPage) -> Self {
        Self {
            branch_id: value.branch_id.map(|id| id.to_string()),
            turns: value.turns.iter().map(Into::into).collect(),
            before: value.before.map(|id| id.to_string()),
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct TurnHistoryPage {
    pub range: TurnHistoryRange,
    pub turns: Vec<TurnView>,
    pub items: Vec<ItemOverview>,
}
impl From<&ash_app::TurnHistoryPage> for TurnHistoryPage {
    fn from(value: &ash_app::TurnHistoryPage) -> Self {
        Self {
            range: (&value.range).into(),
            turns: value
                .turns
                .iter()
                .map(|turn| turn.as_ref().into())
                .collect(),
            items: value.items.iter().map(Into::into).collect(),
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct ItemPage {
    pub range: ItemRange,
    pub items: Vec<ItemOverview>,
}
impl From<&ash_app::ItemPage> for ItemPage {
    fn from(value: &ash_app::ItemPage) -> Self {
        Self {
            range: (&value.range).into(),
            items: value.items.iter().map(Into::into).collect(),
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct QueuePage {
    pub branch_id: String,
    pub after: Option<String>,
    pub turns: Vec<TurnView>,
    pub items: Vec<ItemOverview>,
    pub next: Option<String>,
}
impl From<&ash_app::QueuePage> for QueuePage {
    fn from(value: &ash_app::QueuePage) -> Self {
        Self {
            branch_id: value.branch_id.to_string(),
            after: value.after.map(|o| o.0.to_string()),
            turns: value
                .turns
                .iter()
                .map(|turn| turn.as_ref().into())
                .collect(),
            items: value.items.iter().map(Into::into).collect(),
            next: value.next.map(|o| o.0.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduled_task_detail_and_preview_preserve_source() {
        let source = core::MessageSource::ScheduledTask {
            schedule_id: "00000000-0000-0000-0000-00000000002a".parse().unwrap(),
            scheduled_at: 1_700_000_000_123,
        };
        let expected = serde_json::json!({
            "kind": "scheduled_task",
            "schedule_id": "00000000-0000-0000-0000-00000000002a",
            "scheduled_at": "1700000000123"
        });
        assert_eq!(
            serde_json::to_value(MessageSource::from(&source)).unwrap(),
            expected
        );
        let preview = ash_app::MessageSourcePreview::from(&source);
        assert_eq!(
            serde_json::to_value(MessageSourcePreview::from(&preview)).unwrap(),
            expected
        );
        assert_eq!(
            serde_json::from_value::<core::MessageSource>(serde_json::to_value(&source).unwrap())
                .unwrap(),
            source
        );
    }

    #[test]
    fn bounded_reference_and_result_previews_keep_truncation() {
        let reference = ash_app::ReferencePreview::Selection {
            session_id: core::SessionId::new(),
            items: vec![core::ItemId::new()],
            truncated: true,
        };
        let value = serde_json::to_value(ReferencePreview::from(&reference)).unwrap();
        assert_eq!(value["kind"], "selection");
        assert_eq!(value["truncated"], true);
        let source = ash_app::MessageSourcePreview::AgentFinished {
            execution: core::TurnRef {
                session_id: core::SessionId::new(),
                turn_id: core::TurnId::new(),
            },
            result: ash_app::TurnResultPreview::Stopped {
                reason: ash_app::StopReasonPreview::Other {
                    text: "reason".into(),
                    truncated: true,
                },
            },
        };
        let value = serde_json::to_value(MessageSourcePreview::from(&source)).unwrap();
        insta::assert_json_snapshot!(value["result"], @r#"
        {
          "kind": "stopped",
          "reason": {
            "kind": "other",
            "text": "reason",
            "truncated": true
          }
        }
        "#);
    }

    #[test]
    fn public_tool_preview_uses_phase_and_omits_private_arguments() {
        let item = ash_app::ItemOverview {
            id: core::ItemId::new(),
            turn_id: core::TurnId::new(),
            position: 4,
            durability: ash_app::ItemDurability::Confirmed,
            body: ash_app::ItemPreview::Tool {
                call_id: core::ToolCallId::new(),
                name: "edit".into(),
                phase: ash_app::ItemPhase::Failed,
                description: "bounded summary".into(),
                resource: None,
                waiting_for_agent: false,
            },
        };
        let value = serde_json::to_value(ItemOverview::from(&item)).unwrap();
        assert_eq!(value["durability"], "confirmed");
        assert_eq!(value["body"]["phase"], "failed");
        assert_eq!(value["body"]["description"], "bounded summary");
        assert!(value["body"].get("input").is_none());
    }

    #[test]
    fn item_and_timeline_ranges_share_the_same_wire_shape() {
        let session_id = "00000000-0000-0000-0000-000000000001".parse().unwrap();
        let turn_id = "00000000-0000-0000-0000-000000000002".parse().unwrap();
        let cursor = ash_app::ItemCursor {
            turn_id,
            item_id: "00000000-0000-0000-0000-000000000003".parse().unwrap(),
            position: 7,
        };
        let item = ItemRange::from(&ash_app::ItemRange {
            range_id: "lease".into(),
            session_id,
            turn_id,
            start: 7,
            end: 9,
            before: Some(cursor),
            after: None,
        });
        let timeline = TimelineRange::from(&ash_app::TimelineRange {
            range_id: "lease".into(),
            session_id,
            turn_id,
            start: 7,
            end: 9,
            before: Some(cursor),
            after: None,
        });
        assert_eq!(
            serde_json::to_value(&item).unwrap(),
            serde_json::to_value(&timeline).unwrap()
        );
        insta::assert_json_snapshot!(timeline, @r#"
        {
          "range_id": "lease",
          "session_id": "00000000-0000-0000-0000-000000000001",
          "turn_id": "00000000-0000-0000-0000-000000000002",
          "start": 7,
          "end": 9,
          "before": {
            "turn_id": "00000000-0000-0000-0000-000000000002",
            "item_id": "00000000-0000-0000-0000-000000000003",
            "position": 7
          },
          "after": null
        }
        "#);
    }

    #[test]
    fn timeline_dto_preserves_independent_range_group_and_change_contract() {
        let session = core::SessionId::new();
        let turn = core::TurnId::new();
        let cursor = ash_app::ItemCursor {
            turn_id: turn,
            item_id: core::ItemId::new(),
            position: 7,
        };
        let page = ash_app::ReadPage::Timeline {
            page: ash_app::TimelinePage {
                range: ash_app::TimelineRange {
                    range_id: "range".into(),
                    session_id: session,
                    turn_id: turn,
                    start: 7,
                    end: 8,
                    before: None,
                    after: None,
                },
                rows: vec![ash_app::TimelineRow::Group {
                    start: cursor,
                    end: cursor,
                    item_count: 1,
                    stats: ash_app::TurnStats {
                        tool_calls: 0,
                        edited_files: Some(0),
                        coverage: ash_app::StatsCoverage::Complete,
                    },
                    active: true,
                    failed: false,
                }],
            },
        };
        let json = serde_json::to_value(super::super::ReadPage::from(&page)).unwrap();
        assert_eq!(json["kind"], "timeline");
        assert_eq!(json["page"]["range"]["start"], 7);
        assert_eq!(json["page"]["rows"][0]["kind"], "group");
        assert_eq!(json["page"]["rows"][0]["active"], true);
        let change = ash_app::Change::TimelineChanged {
            session_id: session,
            turn_id: turn,
        };
        let json = serde_json::to_value(super::super::Change::from(&change)).unwrap();
        assert_eq!(json["kind"], "timeline_changed");
        assert_eq!(json["turn_id"], turn.to_string());
    }

    #[test]
    fn unknown_edited_file_count_stays_unknown() {
        let update = ash_app::TurnUpdate {
            session_id: core::SessionId::new(),
            turn_id: core::TurnId::new(),
            state: None,
            has_output: None,
            stats: Some(ash_app::TurnStats {
                tool_calls: 2,
                edited_files: None,
                coverage: ash_app::StatsCoverage::Loaded,
            }),
            copy_item_id: None,
        };
        let value = serde_json::to_value(TurnUpdate::from(&update)).unwrap();
        insta::assert_json_snapshot!(value["stats"], @r#"
        {
          "coverage": "loaded",
          "edited_files": null,
          "tool_calls": 2
        }
        "#);
    }
}
