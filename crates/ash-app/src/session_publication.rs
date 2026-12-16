//! Ordered publication for one selected branch.
//!
//! The Store writer serializes watch registration, live updates and commits.
//! It installs each publication after SQL commit and before the job returns.
//! Storage allocates positions and Item IDs. Transport delivers snapshots in order.

use crate::{storage::db, MessageContentView};
use ash_core::{
    AppError, AshError, BranchId, InputMode, ItemId, QueueOrder, SessionId, Submission,
};
use rusqlite::{Connection, Transaction};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    num::NonZeroU64,
    sync::Arc,
};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

#[path = "catalog_publication.rs"]
mod catalog;
pub use catalog::{CatalogEvent, CatalogSnapshot, OpeningCatalog};
pub(crate) use catalog::{CatalogOwner, CatalogPublication};

type Result<T> = std::result::Result<T, AppError>;

// Count and byte limits together bound the mailbox without serializing payloads.
// These are retained-data budgets, not encoded wire size limits.
const MAX_WATCHES: usize = 64;
const MAILBOX_BATCHES: usize = 16;
const MAX_PAYLOAD_BYTES: usize = 512 * 1024;
pub(crate) const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_RECORDS: usize = 64;
// A terminal publication may add queue, error, execution, session and tail events.
pub(crate) const MAX_PENDING_OUTPUTS: usize = MAX_RECORDS - 5;
const CLOSURE_RESERVE_BYTES: usize = 64 * 1024;
const RECORD_BYTES: usize = 256;

pub type Position = NonZeroU64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BranchScope {
    pub session_id: SessionId,
    pub branch_id: BranchId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct ExecutionId(pub Uuid);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WatchId(pub Uuid);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Text {
    pub text: Arc<String>,
    pub truncated: bool,
}

impl Text {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.text.len() > MAX_TEXT_BYTES {
            return Err(AppError::PayloadTooLarge);
        }
        if self.text.is_empty() {
            return Err(AppError::Conflict);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageText {
    pub id: ItemId,
    pub position: Position,
    pub text: Text,
    pub break_before: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveMessage {
    pub item: MessageText,
    /// Whether the single text slot accepts more UTF-8 bytes.
    pub open: bool,
}

pub(crate) const MAX_REASONING_PREVIEW_BYTES: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reasoning {
    pub id: ItemId,
    pub position: Position,
    pub break_before: bool,
    pub preview: Arc<str>,
    pub elapsed_seconds: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmedReasoning {
    pub item: Reasoning,
    pub incomplete: bool,
}

// Four calls bound a batch to 128 KiB of raw arguments/results at 16 KiB
// each; public previews and the accumulated replay prefix have separate caps.
pub(crate) const MAX_TOOL_BATCH: usize = 4;
pub(crate) const MAX_TOOL_PREVIEW_BYTES: usize = 160;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolItem {
    pub id: ItemId,
    pub position: Position,
    pub break_before: bool,
    pub call_id: ash_core::ToolCallId,
    pub name: Arc<str>,
    pub preview: Arc<str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveToolPhase {
    Preparing,
    Running,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveTool {
    pub item: ToolItem,
    pub phase: ActiveToolPhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolEndPhase {
    Finished,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmedTool {
    pub item: ToolItem,
    pub resource: Option<ash_core::ToolResource>,
    pub phase: ToolEndPhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryPhase {
    Running,
    Finished,
    Failed,
    Cancelled,
}

/// A confirmed observation with a fixed public description, not a prompt body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextItem {
    pub id: ItemId,
    pub position: Position,
    pub break_before: bool,
}

impl ContextItem {
    pub const fn text(&self) -> &'static str {
        "Workspace label updated"
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummaryItem {
    pub id: ItemId,
    pub position: Position,
    pub break_before: bool,
    pub phase: SummaryPhase,
}

impl SummaryItem {
    pub fn preview(&self) -> &'static str {
        match self.phase {
            SummaryPhase::Running => "Compacting context",
            SummaryPhase::Finished => "Context compacted",
            SummaryPhase::Failed => "Compaction failed",
            SummaryPhase::Cancelled => "Compaction cancelled",
        }
    }
}

/// Exact provenance from a trusted same-root sender, never a reply target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentItemReference {
    pub session_id: SessionId,
    pub item_id: ItemId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_index: Option<u64>,
}

/// Historical call identity, not a tool receipt or an invocation grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentInvocationReference {
    pub session_id: SessionId,
    pub execution_id: ExecutionId,
    pub tool_item_id: ItemId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AgentReference {
    Item { target: AgentItemReference },
    Invocation { target: AgentInvocationReference },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentFinished {
    pub session_id: SessionId,
    pub execution_id: ExecutionId,
    pub result: ExecutionOutcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionOutcome {
    Done,
    MaxTokens,
    Cancelled,
    Interrupted,
    Failed(ErrorInfo),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageSource {
    Assistant {
        incomplete: bool,
    },
    User {
        submission: Submission,
    },
    ScheduledTask {
        schedule_id: Uuid,
        scheduled_at: i64,
        submission: Submission,
    },
    Agent {
        source: AgentReference,
        submission: Submission,
    },
    AgentFinished {
        report: AgentFinished,
        submission: Submission,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputSource {
    User,
    ScheduledTask {
        schedule_id: Uuid,
        scheduled_at: i64,
    },
    Agent {
        source: AgentReference,
    },
    AgentFinished {
        report: AgentFinished,
    },
}

impl InputSource {
    pub(crate) fn claimed(self, submission: Submission) -> MessageSource {
        match self {
            Self::User => MessageSource::User { submission },
            Self::Agent { source } => MessageSource::Agent { source, submission },
            Self::AgentFinished { report } => MessageSource::AgentFinished { report, submission },
            Self::ScheduledTask {
                schedule_id,
                scheduled_at,
            } => MessageSource::ScheduledTask {
                schedule_id,
                scheduled_at,
                submission,
            },
        }
    }
}

impl MessageSource {
    pub(crate) fn into_input(self) -> Option<(InputSource, Submission)> {
        match self {
            Self::Assistant { .. } => None,
            Self::User { submission } => Some((InputSource::User, submission)),
            Self::Agent { source, submission } => Some((InputSource::Agent { source }, submission)),
            Self::AgentFinished { report, submission } => {
                Some((InputSource::AgentFinished { report }, submission))
            }
            Self::ScheduledTask {
                schedule_id,
                scheduled_at,
                submission,
            } => Some((
                InputSource::ScheduledTask {
                    schedule_id,
                    scheduled_at,
                },
                submission,
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmedMessage {
    pub id: ItemId,
    pub position: Position,
    pub content: Vec<MessageContentView>,
    pub break_before: bool,
}

impl From<MessageText> for ConfirmedMessage {
    fn from(item: MessageText) -> Self {
        Self {
            id: item.id,
            position: item.position,
            break_before: item.break_before,
            content: vec![MessageContentView::Text {
                text: item.text.text.to_string(),
                truncated: item.text.truncated,
            }],
        }
    }
}

pub(crate) const MAX_CONTENT_SLOTS: usize = 64;

pub(crate) fn content_bytes(content: &[MessageContentView]) -> usize {
    content
        .iter()
        .map(|slot| {
            RECORD_BYTES
                + match slot {
                    MessageContentView::Text { text, .. } => text.len(),
                    MessageContentView::Image {
                        media_type, alt, ..
                    } => media_type.len() + alt.as_ref().map_or(0, String::len),
                }
        })
        .sum()
}

pub(crate) fn validate_content(content: &[MessageContentView]) -> Result<()> {
    if content.is_empty() {
        return Err(AppError::Conflict);
    }
    if content.len() > MAX_CONTENT_SLOTS {
        return Err(AppError::PayloadTooLarge);
    }
    let mut text_bytes = 0usize;
    for (index, slot) in content.iter().enumerate() {
        match slot {
            MessageContentView::Text { text, .. } => {
                text_bytes = text_bytes.saturating_add(text.len())
            }
            MessageContentView::Image {
                content_index,
                media_type,
                alt,
            } if *content_index == index as u64
                && crate::storage::session::image_media_type(media_type)
                && alt.is_none() => {}
            _ => return Err(AppError::Conflict),
        }
    }
    if text_bytes > MAX_TEXT_BYTES {
        return Err(AppError::PayloadTooLarge);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub item: ConfirmedMessage,
    pub source: MessageSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorInfo {
    Timeout,
    ProviderUnavailable,
    Interrupted,
    ExecutionFailed,
}

impl ErrorInfo {
    pub(crate) fn from_code(code: &str) -> Option<Self> {
        [
            Self::Timeout,
            Self::ProviderUnavailable,
            Self::Interrupted,
            Self::ExecutionFailed,
        ]
        .into_iter()
        .find(|info| info.public().0 == code)
    }

    /// Stable code and safe, bounded text; no provider or SDK string is accepted.
    pub fn public(self) -> (&'static str, &'static str) {
        match self {
            Self::Timeout => ("timeout", "The model request timed out."),
            Self::ProviderUnavailable => {
                ("provider_unavailable", "The model provider is unavailable.")
            }
            Self::Interrupted => ("interrupted", "Execution was interrupted."),
            Self::ExecutionFailed => ("execution_failed", "Execution failed."),
        }
    }
}

/// Volatile progress of the engine's current model request, never a history fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryState {
    pub attempt: u32,
    pub max_attempts: u32,
    pub error: ErrorInfo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorItem {
    pub id: ItemId,
    pub position: Position,
    pub break_before: bool,
    pub error: ErrorInfo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueEntry {
    pub id: ItemId,
    pub content: Vec<MessageContentView>,
    pub source: InputSource,
    pub submission: Submission,
    pub mode: InputMode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Queue {
    pub paused: bool,
    pub total: usize,
    pub version: u64,
    pub next: Option<QueueOrder>,
    pub entries: Vec<QueueEntry>,
}

impl Queue {
    fn validate_claim(&self, entry: &QueueEntry, branch: BranchId) -> Result<()> {
        // Visible entries were validated when this queue was installed.
        match self.entries.iter().find(|queued| queued.id == entry.id) {
            Some(queued) if queued == entry => Ok(()),
            None if self
                .next
                .is_some_and(|last| entry.submission.queue_order > last) =>
            {
                entry.validate(branch)
            }
            _ => Err(AppError::Conflict),
        }
    }

    fn validate(&self, branch: BranchId) -> Result<()> {
        if self.entries.len() > MAX_RECORDS {
            return Err(AppError::PayloadTooLarge);
        }
        let mut ids = HashSet::new();
        let mut last = None;
        for entry in &self.entries {
            entry.validate(branch)?;
            let order = entry.submission.queue_order;
            if !ids.insert(entry.id) || last.is_some_and(|pos| pos >= order) {
                return Err(AppError::Conflict);
            }
            last = Some(order);
        }
        match self.total.cmp(&self.entries.len()) {
            std::cmp::Ordering::Equal if self.next.is_none() => Ok(()),
            std::cmp::Ordering::Greater if last.is_some() && self.next == last => Ok(()),
            _ => Err(AppError::Conflict),
        }
    }

    fn bytes(&self) -> usize {
        RECORD_BYTES
            + self
                .entries
                .iter()
                .map(|entry| {
                    RECORD_BYTES + content_bytes(&entry.content) + entry.submission.created_at.len()
                })
                .sum::<usize>()
    }
}

impl QueueEntry {
    fn validate(&self, branch: BranchId) -> Result<()> {
        validate_content(&self.content)?;
        if self.submission.created_at.len() > RECORD_BYTES {
            return Err(AppError::PayloadTooLarge);
        }
        let text_only = |slot: &MessageContentView| matches!(slot, MessageContentView::Text { .. });
        if match self.source {
            InputSource::ScheduledTask { .. } => {
                !matches!(
                    self.submission.original_mode,
                    InputMode::Followup | InputMode::Inject
                ) || !matches!(self.content.as_slice(), [slot] if text_only(slot))
            }
            InputSource::Agent { .. } => !self.content.iter().all(text_only),
            InputSource::AgentFinished { .. } => {
                self.submission.original_mode == InputMode::Followup
            }
            InputSource::User => false,
        } {
            return Err(AppError::Conflict);
        }
        if self.submission.original_branch_id != branch || self.submission.queue_order.0 == 0 {
            return Err(AppError::Conflict);
        }
        Ok(())
    }
}

/// Seed loaded at the owning branch's storage/runtime cut. It contains no history rows.
#[derive(Clone, Debug)]
pub struct Baseline {
    pub history_head: Option<Position>,
    pub tail_closed: bool,
    pub execution_id: Option<ExecutionId>,
    pub held_input_ids: Arc<[ItemId]>,
    pub retry: Option<RetryState>,
    pub last_result: Option<ExecutionResult>,
    pub queue: Arc<Queue>,
    pub live_items: Vec<LiveMessage>,
    pub live_reasoning: Vec<Reasoning>,
    pub live_tools: Vec<LiveTool>,
    pub live_summary: Option<SummaryItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct TaskSummary {
    pub id: Uuid,
    pub title: String,
    pub phase: TaskPhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskPhase {
    Running,
    Finished,
    Failed,
    Cancelled,
    Interrupted,
}

const RECENT_TASKS: usize = 16;

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub watch_id: WatchId,
    pub seq: u64,
    pub baseline: Baseline,
    pub tail_elapsed_ms: Option<u64>,
    pub summary: Option<Arc<SessionSummary>>,
    pub members: Arc<[Arc<SessionSummary>]>,
    pub tasks: Arc<[TaskSummary]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    MessageStarted(LiveMessage),
    MessageUpdated(LiveMessage),
    MessageDelta {
        item_id: ItemId,
        from_bytes: usize,
        delta: Arc<str>,
    },
    MessageAdded(Message),
    MessageEnded(Message),
    ReasoningStarted(Reasoning),
    ReasoningProgress(Reasoning),
    ReasoningEnded(ConfirmedReasoning),
    ToolStarted(LiveTool),
    ToolProgress(LiveTool),
    ToolEnded(ConfirmedTool),
    ContextAdded(ContextItem),
    SummaryStarted(SummaryItem),
    SummaryEnded(SummaryItem),
    ErrorAdded(ErrorItem),
    QueueUpdated(Arc<Queue>),
    ExecutionUpdated(Option<ExecutionId>, Arc<[ItemId]>, Option<RetryState>),
    /// Internal result-only publication for repository fixtures without summaries.
    ExecutionFinished(ExecutionResult),
    SessionUpdated(Arc<SessionSummary>),
    MembersUpdated(Arc<[Arc<SessionSummary>]>),
    TasksUpdated(Arc<[TaskSummary]>),
    TailUpdated(bool),
    ExecutionElapsed(u64),
}

impl Event {
    fn bytes(&self) -> usize {
        RECORD_BYTES
            + match self {
                Self::MessageStarted(message) | Self::MessageUpdated(message) => {
                    message.item.text.text.len()
                }
                Self::MessageDelta { delta, .. } => delta.len(),
                Self::MessageAdded(message) | Self::MessageEnded(message) => {
                    content_bytes(&message.item.content)
                        + match &message.source {
                            MessageSource::User { submission }
                            | MessageSource::Agent { submission, .. }
                            | MessageSource::AgentFinished { submission, .. }
                            | MessageSource::ScheduledTask { submission, .. } => {
                                submission.created_at.len()
                            }
                            MessageSource::Assistant { .. } => 0,
                        }
                }
                Self::ContextAdded(item) => item.text().len(),
                Self::ReasoningStarted(item) | Self::ReasoningProgress(item) => item.preview.len(),
                Self::ReasoningEnded(item) => item.item.preview.len(),
                Self::ToolStarted(tool) | Self::ToolProgress(tool) => tool_bytes(&tool.item),
                Self::ToolEnded(tool) => {
                    tool_bytes(&tool.item)
                        + tool
                            .resource
                            .as_ref()
                            .map_or(0, ash_core::ToolResource::target_bytes)
                }
                Self::QueueUpdated(queue) => queue.bytes(),
                Self::ExecutionUpdated(_, held, retry) => {
                    held.len() * RECORD_BYTES
                        + retry.map_or(0, |value| value.error.public().1.len())
                }
                Self::SessionUpdated(summary) => summary.bytes(),
                Self::MembersUpdated(members) => members_bytes(members),
                Self::TasksUpdated(tasks) => tasks_bytes(tasks),
                _ => 0,
            }
    }
}

fn tasks_bytes(tasks: &[TaskSummary]) -> usize {
    tasks.iter().map(|row| RECORD_BYTES + row.title.len()).sum()
}

fn members_bytes(members: &[Arc<SessionSummary>]) -> usize {
    members.iter().map(|row| RECORD_BYTES + row.bytes()).sum()
}

fn tool_bytes(item: &ToolItem) -> usize {
    item.name.len() + item.call_id.as_str().len() + item.preview.len()
}

pub enum LiveUpdate {
    ToolRunning(ItemId),
    Reasoning(Reasoning),
    Start(LiveMessage),
    Update(LiveMessage),
    Delta {
        item_id: ItemId,
        from_bytes: usize,
        delta: Arc<str>,
    },
}

pub enum MessageCommit {
    /// Non-streamed assistant output.
    Add(MessageText),
    /// Final projection of streamed assistant output, optionally with no live baseline.
    End { item: MessageText, incomplete: bool },
    /// The Store proves ownership and queue membership, even beyond the first window.
    Claim {
        entry: QueueEntry,
        position: Position,
        break_before: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSummary {
    pub session: crate::Session,
    pub usage: ash_core::Usage,
    pub queued: usize,
    pub child_count: u32,
    pub current_step: Option<crate::StepPreview>,
    pub active_started_at: Option<String>,
    pub status: SessionStatus,
    pub last_result: Option<ExecutionResult>,
}

impl SessionSummary {
    fn bytes(&self) -> usize {
        self.session.name.len()
            + self.session.title.as_ref().map_or(0, String::len)
            + self.session.config.model.as_str().len()
            + self.session.created_at.len()
            + self.session.updated_at.len()
            + self.active_started_at.as_ref().map_or(0, String::len)
            + crate::preview::PREVIEW_CHARS * 4
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Idle,
    Running,
    Stopping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionResult {
    Done,
    MaxTokens,
    Cancelled,
    Failed(ErrorInfo),
}

pub enum Finish {
    Done,
    MaxTokens,
    /// SQLite records the private cancellation fact; it never becomes an Item.
    Cancelled,
    Failed(ErrorItem),
    CompactionFailed,
}

pub enum ExecutionCommit {
    Start,
    Continue,
    Retrying(RetryState),
    Recovered,
    Finish(Finish),
}

pub enum ConfirmedOutput {
    Message(Message),
    Reasoning(ConfirmedReasoning),
    Tool(ConfirmedTool),
}

/// Projected facts for one proposed storage transaction, in public position order.
pub enum Commit {
    /// A metadata-only transition; wrap in WithSummary.
    Metadata,
    WithSummary {
        commit: Box<Commit>,
        summary: Arc<SessionSummary>,
    },
    /// Publish the draft only after its position reservation commits.
    ReserveMessage {
        execution_id: ExecutionId,
        live: LiveMessage,
    },
    ReserveReasoning {
        execution_id: ExecutionId,
        live: Reasoning,
    },
    SettleOutput {
        execution_id: ExecutionId,
        items: Vec<ConfirmedOutput>,
        next: Box<Commit>,
    },
    ReserveTool {
        execution_id: ExecutionId,
        item: ToolItem,
    },
    AddContext {
        execution_id: ExecutionId,
        item: ContextItem,
    },
    WithContext {
        commit: Box<Commit>,
        execution_id: ExecutionId,
        item: ContextItem,
    },
    StartSummary {
        execution_id: ExecutionId,
        item: SummaryItem,
    },
    EndSummary {
        execution_id: ExecutionId,
        item: SummaryItem,
    },
    StartLiveSummary {
        execution_id: ExecutionId,
        item: SummaryItem,
    },
    EndLiveSummary {
        execution_id: ExecutionId,
        item: SummaryItem,
    },
    Queue(Arc<Queue>),
    WithElapsed {
        commit: Box<Commit>,
        elapsed_ms: u64,
    },
    Tail(bool),
    Execution {
        id: ExecutionId,
        change: ExecutionCommit,
        messages: Vec<MessageCommit>,
        queue: Option<Arc<Queue>>,
    },
}

impl Commit {
    pub(crate) fn with_elapsed(self, elapsed_ms: Option<u64>) -> Self {
        match elapsed_ms {
            Some(elapsed_ms) => Self::WithElapsed {
                commit: Box::new(self),
                elapsed_ms,
            },
            None => self,
        }
    }
}

/// Result of staging SQL in a writer job. Both paths can return a typed receipt.
pub enum WriteDecision<T> {
    Commit { value: T, publication: Commit },
    Rollback(T),
}

#[derive(Clone)]
struct State {
    history_head: Option<Position>,
    tail_closed: bool,
    execution_id: Option<ExecutionId>,
    held_input_ids: Arc<[ItemId]>,
    retry: Option<RetryState>,
    last_result: Option<ExecutionResult>,
    queue: Arc<Queue>,
    live: BTreeMap<Position, LiveMessage>,
    reasoning: BTreeMap<Position, Reasoning>,
    tools: Vec<LiveTool>,
    summary_item: Option<SummaryItem>,
}

impl State {
    fn baseline(&self) -> Baseline {
        Baseline {
            history_head: self.history_head,
            tail_closed: self.tail_closed,
            execution_id: self.execution_id,
            held_input_ids: self.held_input_ids.clone(),
            retry: self.retry,
            last_result: self.last_result,
            queue: self.queue.clone(),
            live_items: self.live.values().cloned().collect(),
            live_reasoning: self.reasoning.values().cloned().collect(),
            live_tools: self.tools.clone(),
            live_summary: self.summary_item.clone(),
        }
    }

    fn check_size(&self, growth: usize) -> Result<()> {
        if self.live.len() + self.reasoning.len() + self.tools.len() > MAX_PENDING_OUTPUTS
            || self.held_input_ids.len() > MAX_RECORDS
            || self.queue.bytes()
                + growth
                + self.held_input_ids.len() * RECORD_BYTES
                + self.retry.map_or(0, |value| value.error.public().1.len())
                + self
                    .tools
                    .iter()
                    .map(|tool| RECORD_BYTES + tool_bytes(&tool.item))
                    .sum::<usize>()
                + self
                    .reasoning
                    .values()
                    .map(|r| RECORD_BYTES + r.preview.len())
                    .sum::<usize>()
                + self
                    .live
                    .values()
                    .map(|live| 2 * RECORD_BYTES + live.item.text.text.len())
                    .sum::<usize>()
                > MAX_PAYLOAD_BYTES - CLOSURE_RESERVE_BYTES
        {
            return Err(AppError::PayloadTooLarge);
        }
        Ok(())
    }

    fn queue_contains(&self, id: ItemId) -> bool {
        self.queue.entries.iter().any(|entry| entry.id == id)
    }

    fn live_position(&self, id: ItemId) -> Option<Position> {
        if let Some(item) = self.summary_item.as_ref().filter(|item| item.id == id) {
            return Some(item.position);
        }
        if let Some(tool) = self.tools.iter().find(|tool| tool.item.id == id) {
            return Some(tool.item.position);
        }
        if let Some(r) = self.reasoning.values().find(|r| r.id == id) {
            return Some(r.position);
        }
        self.live
            .iter()
            .find_map(|(&position, live)| (live.item.id == id).then_some(position))
    }

    fn latest_live_position(&self) -> Option<Position> {
        self.live
            .keys()
            .next_back()
            .copied()
            .into_iter()
            .chain(self.reasoning.keys().next_back().copied())
            .chain(self.tools.last().map(|tool| tool.item.position))
            .max()
    }

    fn start_message(&mut self, live: LiveMessage) -> Result<()> {
        live.item.text.validate()?;
        let position = live.item.position;
        if self.execution_id.is_none()
            || self.summary_item.is_some()
            || live.open && live.item.text.truncated
            || self
                .latest_live_position()
                .is_some_and(|last| last >= position)
            || self.history_head >= Some(position)
            || self.live_position(live.item.id).is_some()
            || self.queue_contains(live.item.id)
        {
            return Err(AppError::Conflict);
        }
        self.live.insert(position, live);
        Ok(())
    }

    fn apply_live(&mut self, update: LiveUpdate, events: &mut Vec<Event>) -> Result<()> {
        let event = match update {
            LiveUpdate::ToolRunning(item) => {
                let tool = self
                    .tools
                    .iter_mut()
                    .find(|tool| tool.item.id == item && tool.phase == ActiveToolPhase::Preparing)
                    .ok_or(AppError::Conflict)?;
                tool.phase = ActiveToolPhase::Running;
                Event::ToolProgress(tool.clone())
            }

            LiveUpdate::Reasoning(item) => {
                let old = self
                    .reasoning
                    .get_mut(&item.position)
                    .ok_or(AppError::Conflict)?;
                if (old.id, old.position) != (item.id, item.position)
                    || old.elapsed_seconds > item.elapsed_seconds
                    || item.preview.len() > MAX_REASONING_PREVIEW_BYTES
                {
                    return Err(AppError::Conflict);
                }
                if *old == item {
                    return Ok(());
                }
                *old = item.clone();
                Event::ReasoningProgress(item)
            }
            LiveUpdate::Start(live) => {
                self.start_message(live.clone())?;
                Event::MessageStarted(live)
            }
            LiveUpdate::Update(live) => {
                live.item.text.validate()?;
                let old = self
                    .live
                    .get_mut(&live.item.position)
                    .ok_or(AppError::Conflict)?;
                if old.item.id != live.item.id
                    || old.item.break_before != live.item.break_before
                    || live.open && (!old.open || live.item.text.truncated)
                {
                    return Err(AppError::Conflict);
                }
                *old = live.clone();
                Event::MessageUpdated(live)
            }
            LiveUpdate::Delta {
                item_id,
                from_bytes,
                delta,
            } => {
                let live = self
                    .live
                    .values_mut()
                    .find(|live| live.item.id == item_id)
                    .ok_or(AppError::Conflict)?;
                let text = &mut live.item.text.text;
                if !live.open || from_bytes != text.len() || delta.is_empty() {
                    return Err(AppError::Conflict);
                }
                if from_bytes.saturating_add(delta.len()) > MAX_TEXT_BYTES {
                    return Err(AppError::PayloadTooLarge);
                }
                Arc::make_mut(text).push_str(&delta);
                Event::MessageDelta {
                    item_id,
                    from_bytes,
                    delta,
                }
            }
        };
        events.push(event);
        self.tail(false, events)
    }

    fn has_pending_output(&self) -> bool {
        !self.live.is_empty()
            || !self.reasoning.is_empty()
            || !self.tools.is_empty()
            || self.summary_item.is_some()
    }

    fn tail(&mut self, closed: bool, events: &mut Vec<Event>) -> Result<()> {
        if closed && self.has_pending_output() {
            return Err(AppError::Conflict);
        }
        if self.tail_closed != closed {
            self.tail_closed = closed;
            events.push(Event::TailUpdated(closed));
        }
        Ok(())
    }

    fn queue(
        &mut self,
        scope: BranchScope,
        queue: Arc<Queue>,
        events: &mut Vec<Event>,
    ) -> Result<()> {
        queue.validate(scope.branch_id)?;
        if queue.version <= self.queue.version
            || queue
                .entries
                .iter()
                .any(|entry| self.live_position(entry.id).is_some())
        {
            return Err(AppError::Conflict);
        }
        self.queue = queue.clone();
        events.push(Event::QueueUpdated(queue));
        Ok(())
    }

    fn confirm(&mut self, id: ItemId, position: Position, settle: bool) -> Result<()> {
        if self
            .tools
            .first()
            .is_some_and(|tool| tool.item.position <= position)
            || self.summary_item.is_some()
            || self.history_head >= Some(position)
            || self
                .reasoning
                .values()
                .any(|r| r.position <= position || r.id == id)
        {
            return Err(AppError::Conflict);
        }
        if let Some((&earliest, live)) = self.live.first_key_value() {
            if earliest < position || (earliest == position && (!settle || live.item.id != id)) {
                return Err(AppError::Conflict);
            }
            if earliest == position {
                self.live.remove(&position);
            } else if self.live_position(id).is_some() {
                return Err(AppError::Conflict);
            }
        }
        self.history_head = Some(position);
        Ok(())
    }

    fn start_summary(&mut self, item: SummaryItem, events: &mut Vec<Event>) -> Result<()> {
        if self.has_pending_output()
            || item.phase != SummaryPhase::Running
            || self.history_head >= Some(item.position)
        {
            return Err(AppError::Conflict);
        }
        self.summary_item = Some(item.clone());
        events.push(Event::SummaryStarted(item));
        self.tail(false, events)
    }

    fn settle_summary(&mut self, execution_id: ExecutionId, item: &SummaryItem) -> Result<()> {
        if self.execution_id != Some(execution_id)
            || item.phase == SummaryPhase::Running
            || self.summary_item.as_ref().is_none_or(|live| {
                (live.id, live.position, live.break_before)
                    != (item.id, item.position, item.break_before)
            })
        {
            return Err(AppError::Conflict);
        }
        self.summary_item = None;
        self.confirm(item.id, item.position, false)
    }

    fn commit(
        &mut self,
        scope: BranchScope,
        commit: Commit,
        events: &mut Vec<Event>,
    ) -> Result<()> {
        let (commit, summary) = match commit {
            Commit::WithSummary { commit, summary } => (*commit, summary),
            commit => return self.commit_items(scope, commit, events),
        };
        self.commit_items(scope, commit, events)?;
        if summary.bytes() > CLOSURE_RESERVE_BYTES - 5 * RECORD_BYTES {
            return Err(AppError::PayloadTooLarge);
        }
        if summary.session.id != scope.session_id
            || summary.session.selected_branch_id != scope.branch_id
            || summary.queued != self.queue.total
            || summary.last_result != self.last_result
            || self.execution_id.is_some() != summary.active_started_at.is_some()
            || (summary.status != SessionStatus::Idle) != self.execution_id.is_some()
        {
            return Err(AppError::Conflict);
        }
        let index = events
            .iter()
            .position(|event| matches!(event, Event::ExecutionFinished(_)));
        if let Some(index) = index {
            events[index] = Event::SessionUpdated(summary);
        } else {
            events.push(Event::SessionUpdated(summary));
        }
        Ok(())
    }

    fn commit_items(
        &mut self,
        scope: BranchScope,
        commit: Commit,
        events: &mut Vec<Event>,
    ) -> Result<()> {
        let (id, change, messages, queue) = match commit {
            Commit::WithSummary { .. } => return Err(AppError::Conflict),
            Commit::WithElapsed { commit, elapsed_ms } => {
                self.commit_items(scope, *commit, events)?;
                if !self.tail_closed || self.execution_id.is_some() {
                    return Err(AppError::Conflict);
                }
                events.push(Event::ExecutionElapsed(elapsed_ms));
                return Ok(());
            }
            Commit::Metadata => return Ok(()),
            Commit::ReserveMessage { execution_id, live } => {
                if self.execution_id != Some(execution_id) {
                    return Err(AppError::Conflict);
                }
                return self.apply_live(LiveUpdate::Start(live), events);
            }
            Commit::ReserveReasoning { execution_id, live } => {
                if self.execution_id != Some(execution_id)
                    || self.summary_item.is_some()
                    || self
                        .latest_live_position()
                        .is_some_and(|last| last >= live.position)
                    || self.live_position(live.id).is_some()
                    || self.history_head >= Some(live.position)
                    || self.queue_contains(live.id)
                    || live.preview.len() > MAX_REASONING_PREVIEW_BYTES
                {
                    return Err(AppError::Conflict);
                }
                self.reasoning.insert(live.position, live.clone());
                events.push(Event::ReasoningStarted(live));
                return self.tail(false, events);
            }
            Commit::ReserveTool { execution_id, item } => {
                if self.execution_id != Some(execution_id)
                    || self
                        .latest_live_position()
                        .is_some_and(|last| last >= item.position)
                    || self.summary_item.is_some()
                    || self.tools.iter().any(|tool| {
                        tool.item.position >= item.position || tool.item.call_id == item.call_id
                    })
                    || self.history_head >= Some(item.position)
                    || self.queue_contains(item.id)
                    || self.live_position(item.id).is_some()
                    || tool_bytes(&item) > MAX_TOOL_PREVIEW_BYTES
                {
                    return Err(AppError::Conflict);
                }
                let tool = LiveTool {
                    item,
                    phase: ActiveToolPhase::Preparing,
                };
                self.tools.push(tool.clone());
                events.push(Event::ToolStarted(tool));
                return self.tail(false, events);
            }
            Commit::SettleOutput {
                execution_id,
                items,
                next,
            } => {
                if self.execution_id != Some(execution_id) || items.is_empty() {
                    return Err(AppError::Conflict);
                }
                if items.len() > MAX_RECORDS {
                    return Err(AppError::PayloadTooLarge);
                }
                for item in items {
                    match item {
                        ConfirmedOutput::Message(message) => {
                            let live = self
                                .live
                                .get(&message.item.position)
                                .ok_or(AppError::Conflict)?;
                            if ConfirmedMessage::from(live.item.clone()) != message.item
                                || !matches!(message.source, MessageSource::Assistant { .. })
                            {
                                return Err(AppError::Conflict);
                            }
                            self.confirm(message.item.id, message.item.position, true)?;
                            events.push(Event::MessageEnded(message));
                        }
                        ConfirmedOutput::Reasoning(item) => {
                            let live = self
                                .reasoning
                                .get(&item.item.position)
                                .ok_or(AppError::Conflict)?;
                            if (live.id, live.position, &live.preview)
                                != (item.item.id, item.item.position, &item.item.preview)
                            {
                                return Err(AppError::Conflict);
                            }
                            self.reasoning.remove(&item.item.position);
                            self.confirm(item.item.id, item.item.position, false)?;
                            events.push(Event::ReasoningEnded(item));
                        }
                        ConfirmedOutput::Tool(tool) => {
                            let live = self.tools.first().ok_or(AppError::Conflict)?;
                            if live.item != tool.item
                                || (tool.phase == ToolEndPhase::Finished
                                    && live.phase != ActiveToolPhase::Running)
                            {
                                return Err(AppError::Conflict);
                            }
                            self.tools.remove(0);
                            self.confirm(tool.item.id, tool.item.position, false)?;
                            events.push(Event::ToolEnded(tool));
                        }
                    }
                }
                return self.commit_items(scope, *next, events);
            }
            Commit::WithContext {
                commit,
                execution_id,
                item,
            } => {
                self.commit_items(scope, *commit, events)?;
                return self.commit_items(scope, Commit::AddContext { execution_id, item }, events);
            }
            Commit::AddContext { execution_id, item } => {
                if self.execution_id != Some(execution_id)
                    || self.queue_contains(item.id)
                    || self.live_position(item.id).is_some()
                {
                    return Err(AppError::Conflict);
                }
                self.confirm(item.id, item.position, false)?;
                events.push(Event::ContextAdded(item));
                return self.tail(false, events);
            }
            Commit::StartSummary { execution_id, item } => {
                if self.execution_id.is_some() {
                    return Err(AppError::Conflict);
                }
                self.execution_id = Some(execution_id);
                events.push(Event::ExecutionUpdated(
                    Some(execution_id),
                    Arc::default(),
                    None,
                ));
                return self.start_summary(item, events);
            }
            Commit::StartLiveSummary { execution_id, item } => {
                if self.execution_id != Some(execution_id) || self.queue_contains(item.id) {
                    return Err(AppError::Conflict);
                }
                return self.start_summary(item, events);
            }
            Commit::EndLiveSummary { execution_id, item } => {
                self.settle_summary(execution_id, &item)?;
                events.push(Event::SummaryEnded(item));
                return Ok(());
            }
            Commit::EndSummary { execution_id, item } => {
                self.settle_summary(execution_id, &item)?;
                let finish = match item.phase {
                    SummaryPhase::Finished => Finish::Done,
                    SummaryPhase::Cancelled => Finish::Cancelled,
                    SummaryPhase::Failed => Finish::CompactionFailed,
                    SummaryPhase::Running => return Err(AppError::Conflict),
                };
                events.push(Event::SummaryEnded(item));
                return self.commit_items(
                    scope,
                    Commit::Execution {
                        id: execution_id,
                        change: ExecutionCommit::Finish(finish),
                        messages: vec![],
                        queue: None,
                    },
                    events,
                );
            }
            Commit::Queue(queue) => return self.queue(scope, queue, events),
            Commit::Tail(closed) => return self.tail(closed, events),
            Commit::Execution {
                id,
                change,
                messages,
                queue,
            } => (id, change, messages, queue),
        };
        if messages.len() > MAX_RECORDS {
            return Err(AppError::PayloadTooLarge);
        }
        let starting = matches!(change, ExecutionCommit::Start);
        let expected = if starting { None } else { Some(id) };
        if self.execution_id != expected {
            return Err(AppError::Conflict);
        }
        let mut ids = HashSet::new();
        let mut claims = Vec::new();
        let added = !messages.is_empty();
        for write in messages {
            let (item, source, settle) = match write {
                MessageCommit::Add(item) => {
                    item.text.validate()?;
                    (
                        item.into(),
                        MessageSource::Assistant { incomplete: false },
                        false,
                    )
                }
                MessageCommit::End { item, incomplete } => {
                    if self
                        .live
                        .get(&item.position)
                        .is_some_and(|live| live.item.break_before != item.break_before)
                    {
                        return Err(AppError::Conflict);
                    }
                    item.text.validate()?;
                    (item.into(), MessageSource::Assistant { incomplete }, true)
                }
                MessageCommit::Claim {
                    entry,
                    position,
                    break_before,
                } => {
                    self.queue.validate_claim(&entry, scope.branch_id)?;
                    claims.push(entry.id);
                    let item = ConfirmedMessage {
                        id: entry.id,
                        position,
                        content: entry.content,
                        break_before,
                    };
                    (item, entry.source.claimed(entry.submission), false)
                }
            };
            if !ids.insert(item.id)
                || (matches!(source, MessageSource::Assistant { .. })
                    && self.queue_contains(item.id))
            {
                return Err(AppError::Conflict);
            }
            self.confirm(item.id, item.position, settle)?;
            let message = Message { item, source };
            events.push(if settle {
                Event::MessageEnded(message)
            } else {
                Event::MessageAdded(message)
            });
        }
        if !claims.is_empty()
            && queue
                .as_ref()
                .is_none_or(|queue| self.queue.total.checked_sub(claims.len()) != Some(queue.total))
        {
            return Err(AppError::Conflict);
        }
        if let ExecutionCommit::Finish(Finish::Failed(error)) = &change {
            if !ids.insert(error.id) || self.queue_contains(error.id) {
                return Err(AppError::Conflict);
            }
        }
        if let Some(queue) = queue {
            if queue.entries.iter().any(|entry| ids.contains(&entry.id)) {
                return Err(AppError::Conflict);
            }
            self.queue(scope, queue, events)?;
        }
        match change {
            ExecutionCommit::Start | ExecutionCommit::Continue => {
                self.execution_id = Some(id);
                if starting || !claims.is_empty() {
                    let mut held = self.held_input_ids.to_vec();
                    held.extend(claims);
                    self.held_input_ids = held.into();
                    events.push(Event::ExecutionUpdated(
                        Some(id),
                        self.held_input_ids.clone(),
                        self.retry,
                    ));
                }
            }
            ExecutionCommit::Retrying(next) => {
                let expected_attempt = self
                    .retry
                    .map_or(Some(2), |retry| retry.attempt.checked_add(1));
                if !claims.is_empty()
                    || Some(next.attempt) != expected_attempt
                    || next.attempt > next.max_attempts
                    || self
                        .retry
                        .is_some_and(|retry| retry.max_attempts != next.max_attempts)
                {
                    return Err(AppError::Conflict);
                }
                self.retry = Some(next);
                events.push(Event::ExecutionUpdated(
                    Some(id),
                    self.held_input_ids.clone(),
                    self.retry,
                ));
            }
            ExecutionCommit::Recovered => {
                if !claims.is_empty() {
                    return Err(AppError::Conflict);
                }
                if self.retry.take().is_some() {
                    events.push(Event::ExecutionUpdated(
                        Some(id),
                        self.held_input_ids.clone(),
                        None,
                    ));
                }
            }
            ExecutionCommit::Finish(finish) => {
                let result = match finish {
                    Finish::Done => ExecutionResult::Done,
                    Finish::MaxTokens => ExecutionResult::MaxTokens,
                    Finish::Cancelled => ExecutionResult::Cancelled,
                    Finish::CompactionFailed => ExecutionResult::Failed(ErrorInfo::ExecutionFailed),
                    Finish::Failed(error) => {
                        self.confirm(error.id, error.position, false)?;
                        let info = error.error;
                        events.push(Event::ErrorAdded(error));
                        ExecutionResult::Failed(info)
                    }
                };
                self.execution_id = None;
                self.last_result = Some(result);
                self.held_input_ids = Arc::default();
                self.retry = None;
                events.push(Event::ExecutionUpdated(None, Arc::default(), None));
                events.push(Event::ExecutionFinished(result));
                return self.tail(true, events);
            }
        }
        if added {
            self.tail(false, events)?;
        }
        Ok(())
    }
}

pub(crate) struct Publication {
    state: State,
    events: Arc<[Event]>,
}

fn oversized(events: &[Event]) -> bool {
    events.len() > MAX_RECORDS || events.iter().map(Event::bytes).sum::<usize>() > MAX_PAYLOAD_BYTES
}

impl Publication {
    pub(crate) fn summary(&self) -> Option<Arc<SessionSummary>> {
        self.events.iter().find_map(|event| match event {
            Event::SessionUpdated(summary) => Some(summary.clone()),
            _ => None,
        })
    }

    fn build(state: State, events: Vec<Event>) -> Result<Self> {
        state.check_size(0)?;
        if oversized(&events) {
            return Err(AppError::PayloadTooLarge);
        }
        Ok(Self {
            state,
            events: events.into(),
        })
    }
}

/// The ordered owner of one current branch's baseline and private watch mailboxes.
pub struct SessionPublication {
    scope: BranchScope,
    state: State,
    watches: HashMap<WatchId, Mailbox<Event>>,
    catalog: Option<CatalogOwner>,
    members: Arc<[Arc<SessionSummary>]>,
    tasks: Arc<[TaskSummary]>,
    pending: Vec<Event>,
    valid: bool,
}

impl SessionPublication {
    pub fn new(scope: BranchScope, seed: Baseline) -> Result<Self> {
        seed.queue.validate(scope.branch_id)?;
        if seed.live_items.len() > MAX_RECORDS {
            return Err(AppError::PayloadTooLarge);
        }
        if (seed.execution_id.is_none()
            && (!seed.held_input_ids.is_empty() || seed.retry.is_some()))
            || seed.live_summary.is_some()
            || !seed.live_tools.is_empty()
            || !seed.live_reasoning.is_empty()
            || (seed.tail_closed && !seed.live_items.is_empty())
        {
            return Err(AppError::Conflict);
        }
        let mut state = State {
            history_head: seed.history_head,
            tail_closed: seed.tail_closed,
            execution_id: seed.execution_id,
            held_input_ids: seed.held_input_ids,
            retry: seed.retry,
            last_result: seed.last_result,
            queue: seed.queue,
            live: BTreeMap::new(),
            reasoning: BTreeMap::new(),
            tools: vec![],
            summary_item: None,
        };
        for item in seed.live_items {
            state.start_message(item)?;
        }
        state.check_size(0)?;
        Ok(Self {
            scope,
            state,
            watches: HashMap::new(),
            catalog: None,
            members: Arc::from([]),
            tasks: Arc::from([]),
            pending: Vec::new(),
            valid: true,
        })
    }

    pub(crate) fn execution(&self) -> Option<ExecutionId> {
        self.state.execution_id
    }

    pub(crate) fn scope(&self) -> BranchScope {
        self.scope
    }

    pub(crate) fn check_scope(&self, target: BranchScope) -> Result<()> {
        if target.session_id != self.scope.session_id {
            return Err(AppError::NotFound);
        }
        if target.branch_id != self.scope.branch_id {
            return Err(AppError::Conflict);
        }
        Ok(())
    }

    /// The caller has already checked access to the requested session and branch.
    pub fn open(&mut self, target: BranchScope) -> Result<OpeningWatch> {
        self.check_valid()?;
        self.check_scope(target)?;
        self.open_current()
    }

    /// Register and capture the snapshot in the same writer job that validated the branch.
    pub(crate) fn open_current(&mut self) -> Result<OpeningWatch> {
        let stream = register(&mut self.watches)?;
        Ok(OpeningWatch {
            snapshot: Snapshot {
                watch_id: stream.watch_id,
                seq: 0,
                baseline: self.state.baseline(),
                tail_elapsed_ms: None,
                summary: None,
                members: self.members.clone(),
                tasks: self.tasks.clone(),
            },
            stream,
        })
    }

    /// Release a watch without altering execution or reporting an error.
    pub fn close(&mut self, watch_id: WatchId) {
        if let Some(mailbox) = self.watches.remove(&watch_id) {
            mailbox.close.send_replace(Some(Closure::Released));
        }
    }

    /// Close one watch, for example if its access has been revoked.
    pub fn revoke(&mut self, watch_id: WatchId, reason: CloseReason) {
        if let Some(mailbox) = self.watches.remove(&watch_id) {
            mailbox.close.send_replace(Some(Closure::Failed(reason)));
        }
    }

    pub(crate) fn retry(&self) -> Option<RetryState> {
        self.state.retry
    }

    pub(crate) fn latest_message(&self) -> Option<&MessageText> {
        self.state.live.last_key_value().map(|(_, live)| &live.item)
    }

    pub(crate) fn current_messages(&self) -> impl Iterator<Item = &LiveMessage> {
        self.state.live.values()
    }

    #[cfg(test)]
    pub(crate) fn live_message(&self, id: ItemId) -> Result<&LiveMessage> {
        self.check_valid()?;
        self.state
            .live
            .values()
            .find(|live| live.item.id == id)
            .ok_or(AppError::Conflict)
    }

    pub(crate) fn input_capacity(&self) -> usize {
        MAX_RECORDS - self.state.held_input_ids.len()
    }

    pub(crate) fn holds_input(&self, execution: ExecutionId, item: ItemId) -> Result<bool> {
        self.check_valid()?;
        Ok(self.state.execution_id == Some(execution) && self.state.held_input_ids.contains(&item))
    }

    /// Publish a live change for the exact active execution. It cannot advance history.
    pub fn publish_live(&mut self, id: ExecutionId, update: LiveUpdate) -> Result<()> {
        self.check_valid()?;
        if self.state.execution_id != Some(id) {
            return Err(AppError::Conflict);
        }
        let mut events = Vec::new();
        if let LiveUpdate::Delta { ref delta, .. } = update {
            // A delta plus the optional tail event fits the batch budget. Check
            // retained bytes before mutating the draft shared with snapshots.
            self.state.check_size(delta.len())?;
            self.state.apply_live(update, &mut events)?;
            self.emit(events.into());
        } else {
            let mut state = self.state.clone();
            state.apply_live(update, &mut events)?;
            self.publish(Publication::build(state, events)?);
        }
        Ok(())
    }

    /// Run a flat write inside one serialized `Store::call` job. Stage SQL for
    /// `scope` and derive `Commit` from the transaction's returned or read rows.
    /// The closure must not issue outer transaction control or publish anything.
    /// A successful receipt means COMMIT or explicit rollback completed. After
    /// `OutcomeUnknown`, rebuild at a durable cut; do not reuse the writer
    /// connection if it could not return to autocommit.
    pub fn write<T>(
        &mut self,
        connection: &mut Connection,
        stage: impl FnOnce(
            &Transaction<'_>,
            BranchScope,
        ) -> std::result::Result<WriteDecision<T>, AshError>,
    ) -> std::result::Result<T, AshError> {
        self.check_valid()?;
        let tx = connection.transaction().map_err(db)?;
        let decision = stage(&tx, self.scope);
        if tx.is_autocommit() {
            // A statement or hook may have ended the outer transaction. Do not
            // infer the outcome solely from seeing autocommit restored.
            self.invalidate();
            return Err(AppError::OutcomeUnknown.into());
        }
        let (value, publication) = match decision.and_then(|decision| match decision {
            WriteDecision::Commit { value, publication } => {
                Ok((value, Some(self.plan_commit(publication)?)))
            }
            WriteDecision::Rollback(value) => Ok((value, None)),
        }) {
            Ok((value, Some(publication))) => (value, publication),
            result => {
                if tx.rollback().is_err() {
                    self.invalidate();
                    return Err(AppError::OutcomeUnknown.into());
                }
                return result.map(|(value, _)| value);
            }
        };
        let prepared = PreparedCommit::new(self, publication);
        // Transaction::commit consumes the handle and tries rollback on Drop,
        // hiding whether the transaction was still active after a COMMIT error.
        match tx.execute_batch("COMMIT") {
            Ok(()) => {
                prepared.committed();
                Ok(value)
            }
            Err(error) if !tx.is_autocommit() && tx.rollback().is_ok() => {
                prepared.rejected();
                Err(db(error))
            }
            Err(_) => Err(AppError::OutcomeUnknown.into()),
        }
    }

    #[cfg(test)]
    fn prepare_commit(&mut self, commit: Commit) -> Result<PreparedCommit<'_>> {
        self.check_valid()?;
        let publication = self.plan_commit(commit)?;
        Ok(PreparedCommit::new(self, publication))
    }

    pub(crate) fn plan_commit(&self, commit: Commit) -> Result<Publication> {
        let mut state = self.state.clone();
        let mut events = Vec::new();
        state.commit(self.scope, commit, &mut events)?;
        Publication::build(state, events)
    }

    pub(crate) fn check_valid(&self) -> Result<()> {
        if self.valid {
            Ok(())
        } else {
            Err(AppError::StorageUnavailable)
        }
    }

    pub(crate) fn bind_catalog(&mut self, catalog: CatalogOwner) {
        self.catalog = Some(catalog);
    }

    pub(crate) fn publish(&mut self, publication: Publication) {
        self.state = publication.state;
        self.emit(publication.events);
    }

    fn emit(&mut self, events: Arc<[Event]>) {
        if events.is_empty() {
            return;
        }
        if let Some(catalog) = &self.catalog {
            let mut catalog = catalog.lock();
            catalog.mark_detail(self.scope.session_id);
            for event in events.iter() {
                if let Event::SessionUpdated(row) = event {
                    catalog.mark_members(row.session.root_id);
                    catalog.upsert(row.clone());
                }
            }
            self.pending.extend(events.iter().cloned());
        } else {
            self.watches
                .retain(|&id, mailbox| mailbox.send(id, &events));
        }
    }

    pub(crate) fn has_running_tasks(&self) -> bool {
        self.tasks
            .iter()
            .any(|task| task.phase == TaskPhase::Running)
    }

    pub(crate) fn start_task(&mut self, id: Uuid, title: String) -> Result<()> {
        self.check_valid()?;
        let mut tasks = self.tasks.to_vec();
        if tasks.iter().any(|task| task.id == id) {
            return Err(AppError::Conflict);
        }
        tasks.push(TaskSummary {
            id,
            title,
            phase: TaskPhase::Running,
        });
        self.update_tasks(tasks);
        Ok(())
    }

    pub(crate) fn finish_task(&mut self, id: Uuid, phase: TaskPhase) -> Result<()> {
        self.check_valid()?;
        let mut tasks = self.tasks.to_vec();
        let task = tasks
            .iter_mut()
            .find(|task| task.id == id)
            .ok_or(AppError::NotFound)?;
        if task.phase != TaskPhase::Running || phase == TaskPhase::Running {
            return Err(AppError::Conflict);
        }
        task.phase = phase;
        self.update_tasks(tasks);
        Ok(())
    }

    fn update_tasks(&mut self, mut tasks: Vec<TaskSummary>) {
        let mut terminal = tasks
            .iter()
            .filter(|task| task.phase != TaskPhase::Running)
            .count();
        tasks.retain(|task| {
            if terminal > RECENT_TASKS && task.phase != TaskPhase::Running {
                terminal -= 1;
                false
            } else {
                true
            }
        });
        self.tasks = tasks.into();
        let events = Arc::from([Event::TasksUpdated(self.tasks.clone())]);
        self.watches
            .retain(|&id, mailbox| mailbox.send(id, &events));
    }

    pub(crate) fn stage_members(&mut self, members: Arc<[Arc<SessionSummary>]>) -> bool {
        if self.members == members || !self.valid {
            return false;
        }
        self.members = members.clone();
        self.pending.push(Event::MembersUpdated(members));
        true
    }

    pub(crate) fn flush_detail(&mut self) {
        let events = std::mem::take(&mut self.pending);
        if !self.valid || events.is_empty() {
            return;
        }
        if oversized(&events) {
            close_all(&mut self.watches, CloseReason::Overloaded);
        } else {
            let events: Arc<[Event]> = events.into();
            self.watches
                .retain(|&id, mailbox| mailbox.send(id, &events));
        }
    }

    pub(crate) fn deleted(&mut self) {
        self.valid = false;
        close_all(&mut self.watches, CloseReason::NotFound);
    }

    pub(crate) fn invalidate(&mut self) {
        self.valid = false;
        close_all(&mut self.watches, CloseReason::StorageUnavailable);
        if let Some(catalog) = &self.catalog {
            catalog.lock().invalidate();
        }
    }
}

impl Drop for SessionPublication {
    fn drop(&mut self) {
        close_all(&mut self.watches, CloseReason::StorageUnavailable);
    }
}

/// A checked transition awaiting a storage result. Dropping it unresolved closes
/// the watches and prevents more opens on the stale baseline. Rebuild from an
/// authoritative cut before admitting another watch after uncertainty.
#[must_use = "resolve the storage outcome before returning to the ordered owner"]
struct PreparedCommit<'a> {
    publication: Option<Publication>,
    owner: &'a mut SessionPublication,
}

impl<'a> PreparedCommit<'a> {
    fn new(owner: &'a mut SessionPublication, publication: Publication) -> Self {
        Self {
            publication: Some(publication),
            owner,
        }
    }

    /// Call only after storage confirms the matching transaction is durable.
    fn committed(mut self) {
        if let Some(publication) = self.publication.take() {
            self.owner.publish(publication);
        }
    }

    /// Discard only when storage confirms the proposed write did not commit.
    fn rejected(mut self) {
        self.publication.take();
    }
}

impl Drop for PreparedCommit<'_> {
    fn drop(&mut self) {
        if self.publication.is_some() {
            self.owner.invalidate();
        }
    }
}

pub struct OpeningWatch {
    snapshot: Snapshot,
    stream: Watch,
}

impl OpeningWatch {
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    pub(crate) fn with_tail_elapsed(mut self, elapsed_ms: Option<u64>) -> Self {
        self.snapshot.tail_elapsed_ms = elapsed_ms;
        self
    }

    pub(crate) fn with_summary(mut self, summary: Arc<SessionSummary>) -> Result<Self> {
        if self.snapshot.members.len() > MAX_RECORDS
            || summary.bytes()
                + members_bytes(&self.snapshot.members)
                + tasks_bytes(&self.snapshot.tasks)
                > MAX_PAYLOAD_BYTES
        {
            return Err(AppError::PayloadTooLarge);
        }
        self.snapshot.summary = Some(summary);
        Ok(self)
    }

    /// Release the receiver only after enqueueing the snapshot response on the
    /// same ordered transport. Updates can already be queued, but not read.
    pub fn start_after_snapshot(self) -> Watch {
        self.stream
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch<E = Event> {
    pub watch_id: WatchId,
    pub seq: u64,
    pub events: Arc<[E]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    Overloaded,
    NotFound,
    Forbidden,
    StorageUnavailable,
}

#[derive(Clone, Copy)]
enum Closure {
    Released,
    Failed(CloseReason),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Delivery<E = Event> {
    Batch(Batch<E>),
    Closed {
        watch_id: WatchId,
        reason: CloseReason,
    },
}

struct Mailbox<E> {
    sender: mpsc::Sender<Batch<E>>,
    close: watch::Sender<Option<Closure>>,
    seq: u64,
}

impl<E> Mailbox<E> {
    fn send(&mut self, watch_id: WatchId, events: &Arc<[E]>) -> bool {
        if let Some(seq) = self.seq.checked_add(1) {
            match self.sender.try_send(Batch {
                watch_id,
                seq,
                events: events.clone(),
            }) {
                Ok(()) => {
                    self.seq = seq;
                    return true;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => return false,
                Err(mpsc::error::TrySendError::Full(_)) => {}
            }
        }
        self.close
            .send_replace(Some(Closure::Failed(CloseReason::Overloaded)));
        false
    }
}

fn register<E>(watches: &mut HashMap<WatchId, Mailbox<E>>) -> Result<Watch<E>> {
    watches.retain(|_, mailbox| !mailbox.sender.is_closed());
    if watches.len() == MAX_WATCHES {
        return Err(AppError::Overloaded);
    }
    let watch_id = WatchId(Uuid::new_v4());
    let (sender, receiver) = mpsc::channel(MAILBOX_BATCHES);
    let (close, closed) = watch::channel(None);
    watches.insert(
        watch_id,
        Mailbox {
            sender,
            close,
            seq: 0,
        },
    );
    Ok(Watch {
        watch_id,
        receiver,
        closed,
        done: false,
    })
}

fn close_all<E>(watches: &mut HashMap<WatchId, Mailbox<E>>, reason: CloseReason) {
    for (_, mailbox) in watches.drain() {
        mailbox.close.send_replace(Some(Closure::Failed(reason)));
    }
}

pub struct Watch<E = Event> {
    watch_id: WatchId,
    receiver: mpsc::Receiver<Batch<E>>,
    closed: watch::Receiver<Option<Closure>>,
    done: bool,
}

impl<E> Watch<E> {
    pub async fn recv(&mut self) -> Option<Delivery<E>> {
        while !self.done {
            let closure = *self.closed.borrow();
            if let Some(closure) = closure {
                self.done = true;
                self.receiver.close();
                while self.receiver.try_recv().is_ok() {}
                return match closure {
                    Closure::Released => None,
                    Closure::Failed(reason) => Some(Delivery::Closed {
                        watch_id: self.watch_id,
                        reason,
                    }),
                };
            }
            tokio::select! {
                biased;
                changed = self.closed.changed() => {
                    if changed.is_err() { return None; }
                }
                batch = self.receiver.recv() => return batch.map(Delivery::Batch),
            }
        }
        None
    }
}

#[cfg(test)]
#[path = "session_publication_tests.rs"]
mod tests;
