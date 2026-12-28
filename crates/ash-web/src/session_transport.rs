//! Catalog and session watches, Item history and mutations.
pub use super::RpcSender;
use super::{
    business, parse, revision, submission_error, value, Archive, ArchiveBatch, ChildDefaultModel,
    DefaultModel, Empty, ExecutionTarget, ProjectCreate, ProjectParam, ProjectRename,
    ProjectReorder, RenameSession, Revision, Root, SessionModel, SessionParam, TerminalParam,
};
use ash_app::{
    session::{
        HistoryCut, HistoryDirection, HistoryItem as AppHistoryItem, HistoryPage, HistoryRead,
        ItemDetail, MessageDetail, QueueCursor, SummaryDetail, ToolDetail, HISTORY_PAGE_LIMIT,
    },
    session_publication as app, GitBranch, SessionOptions,
};
use ash_core::{AppError, BranchId, InputMode, ItemId, QueueOrder, SessionId, Submission};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use jsonrpc_core::{Id, Output, Version};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateSessionParams {
    session_id: SessionId,
    project_id: ash_core::ProjectId,
    model: Option<String>,
    #[serde(default)]
    git_branch: GitBranch,
    child_model: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartSessionParams {
    session_id: SessionId,
    project_id: ash_core::ProjectId,
    model: String,
    input_item_id: ItemId,
    input: super::dto::Input,
    #[serde(default)]
    git_branch: GitBranch,
    child_model: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendInputParams {
    branch_id: BranchId,
    input_item_id: ItemId,
    input: super::dto::Input,
    mode: InputMode,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputTarget {
    session_id: SessionId,
    input_item_id: ItemId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HeldInputTarget {
    session_id: SessionId,
    execution_id: app::ExecutionId,
    input_item_id: ItemId,
}

#[derive(Serialize)]
struct Withdrawal {
    input: super::dto::Input,
    mode: InputMode,
}

#[derive(Serialize, ts_rs::TS)]
#[ts(rename = "Submission")]
pub(crate) struct Submitted<'a> {
    #[ts(type = "string")]
    original_branch_id: BranchId,
    #[ts(type = "InputMode")]
    original_mode: InputMode,
    queue_order: String,
    created_at: &'a str,
}

impl<'a> From<&'a Submission> for Submitted<'a> {
    fn from(value: &'a Submission) -> Self {
        Self {
            original_branch_id: value.original_branch_id,
            original_mode: value.original_mode,
            queue_order: value.queue_order.0.to_string(),
            created_at: &value.created_at,
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Source {
    User,
    Assistant,
    Agent(app::AgentReference),
    Script {
        parent_tool_id: ItemId,
    },
    Plugin,
    CommandFinished {
        command_id: ash_core::TerminalId,
    },
    AgentFinished {
        session_id: SessionId,
        execution_id: app::ExecutionId,
        result: AgentFinishResult,
    },
    ScheduledTask {
        schedule_id: String,
        scheduled_at: String,
    },
}

impl From<app::InputSource> for Source {
    fn from(source: app::InputSource) -> Self {
        match source {
            app::InputSource::Plugin { .. } => Self::Plugin,
            app::InputSource::User => Self::User,
            app::InputSource::Script { parent_tool_id } => Self::Script { parent_tool_id },
            app::InputSource::CommandFinished { command_id } => {
                Self::CommandFinished { command_id }
            }
            app::InputSource::Agent { source } => Self::Agent(source),
            app::InputSource::AgentFinished { report } => Self::AgentFinished {
                session_id: report.session_id,
                execution_id: report.execution_id,
                result: report.result.into(),
            },
            app::InputSource::ScheduledTask {
                schedule_id,
                scheduled_at,
            } => Self::ScheduledTask {
                schedule_id: schedule_id.to_string(),
                scheduled_at: scheduled_at.to_string(),
            },
        }
    }
}

#[derive(Serialize)]
struct MessageFields<'a> {
    source: Source,
    content: std::borrow::Cow<'a, [ash_app::MessageContentView]>,
    submission: Option<Submitted<'a>>,
}

impl<'a> MessageFields<'a> {
    fn new(
        content: impl Into<std::borrow::Cow<'a, [ash_app::MessageContentView]>>,
        source: Source,
        submission: Option<&'a Submission>,
    ) -> Self {
        Self {
            source,
            content: content.into(),
            submission: submission.map(Into::into),
        }
    }
}

#[derive(Serialize)]
struct Message<'a> {
    id: ItemId,
    position: String,
    kind: &'static str,
    #[serde(flatten)]
    fields: MessageFields<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    break_before: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    incomplete: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    open_text: Option<&'static [usize]>,
}

impl<'a> Message<'a> {
    fn new(
        id: ItemId,
        position: app::Position,
        break_before: bool,
        fields: MessageFields<'a>,
    ) -> Self {
        Self {
            id,
            position: position.to_string(),
            kind: "message",
            fields,
            break_before: break_before.then_some(true),
            incomplete: None,
            open_text: None,
        }
    }

    fn confirmed(message: &'a app::Message) -> Self {
        let (source, submission, incomplete) = match &message.source {
            app::MessageSource::Plugin { submission, .. } => {
                (Source::Plugin, Some(submission), None)
            }
            app::MessageSource::User { submission } => (Source::User, Some(submission), None),
            app::MessageSource::Agent { source, submission } => {
                (Source::Agent(*source), Some(submission), None)
            }
            app::MessageSource::Script {
                parent_tool_id,
                submission,
            } => (
                Source::Script {
                    parent_tool_id: *parent_tool_id,
                },
                Some(submission),
                None,
            ),
            app::MessageSource::CommandFinished {
                command_id,
                submission,
            } => (
                Source::CommandFinished {
                    command_id: *command_id,
                },
                Some(submission),
                None,
            ),
            app::MessageSource::AgentFinished { report, submission } => (
                Source::from(app::InputSource::AgentFinished { report: *report }),
                Some(submission),
                None,
            ),
            app::MessageSource::ScheduledTask {
                schedule_id,
                scheduled_at,
                submission,
            } => (
                Source::from(app::InputSource::ScheduledTask {
                    schedule_id: *schedule_id,
                    scheduled_at: *scheduled_at,
                }),
                Some(submission),
                None,
            ),
            app::MessageSource::Assistant { incomplete } => {
                (Source::Assistant, None, incomplete.then_some(true))
            }
        };
        let item = &message.item;
        Self {
            incomplete,
            ..Self::new(
                item.id,
                item.position,
                item.break_before,
                MessageFields::new(item.content.as_slice(), source, submission),
            )
        }
    }

    fn live(message: &'a app::LiveMessage) -> Self {
        let item = &message.item;
        Self {
            open_text: Some(if message.open { &[0] } else { &[] }),
            ..Self::new(
                item.id,
                item.position,
                item.break_before,
                MessageFields::new(
                    vec![ash_app::MessageContentView::Text {
                        text: item.text.text.to_string(),
                        truncated: item.text.truncated,
                    }],
                    Source::Assistant,
                    None,
                ),
            )
        }
    }
}

#[derive(Serialize)]
struct QueueEntry<'a> {
    id: ItemId,
    #[serde(flatten)]
    fields: MessageFields<'a>,
    mode: InputMode,
}

#[derive(Serialize)]
struct Queue<'a> {
    paused: bool,
    total: usize,
    version: String,
    next: Option<String>,
    entries: Vec<QueueEntry<'a>>,
}

impl<'a> From<&'a app::Queue> for Queue<'a> {
    fn from(queue: &'a app::Queue) -> Self {
        Self {
            paused: queue.paused,
            total: queue.total,
            version: queue.version.to_string(),
            next: queue_next(queue.version, &queue.entries, queue.next),
            entries: queue_entries(&queue.entries),
        }
    }
}

fn queue_entries(entries: &[app::QueueEntry]) -> Vec<QueueEntry<'_>> {
    entries
        .iter()
        .map(|entry| QueueEntry {
            id: entry.id,
            fields: MessageFields::new(
                entry.content.as_slice(),
                entry.source.into(),
                Some(&entry.submission),
            ),
            mode: entry.mode,
        })
        .collect()
}

fn queue_next(
    version: u64,
    entries: &[app::QueueEntry],
    next: Option<QueueOrder>,
) -> Option<String> {
    next.zip(entries.last()).map(|(order, last)| {
        URL_SAFE_NO_PAD.encode(format!(
            "{}:{version}:{}",
            last.submission.original_branch_id, order.0
        ))
    })
}

fn queue_cursor(encoded: &str) -> Option<QueueCursor> {
    if encoded.len() > 106 {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(encoded).ok()?;
    let (branch, tail) = std::str::from_utf8(&bytes).ok()?.split_once(':')?;
    let (version, order) = tail.split_once(':')?;
    let order = order.parse::<i64>().ok().filter(|order| *order > 0)?;
    Some(QueueCursor {
        branch_id: branch.parse().ok()?,
        version: version.parse().ok()?,
        order: QueueOrder(order as u64),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueRequest {
    session_id: SessionId,
    branch_id: BranchId,
    after: String,
    version: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Promote {
    branch_id: BranchId,
    input_item_id: ItemId,
    execution_id: app::ExecutionId,
}

#[derive(Serialize)]
struct QueuePage<'a> {
    version: String,
    entries: Vec<QueueEntry<'a>>,
    next: Option<String>,
}

#[derive(Serialize)]
struct WatchHead {
    watch_id: String,
    seq: String,
}

impl WatchHead {
    fn new(watch_id: app::WatchId, seq: u64) -> Self {
        Self {
            watch_id: watch_id.0.to_string(),
            seq: seq.to_string(),
        }
    }
}

#[derive(Serialize)]
struct SessionSummary<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<&'a app::SessionWorktree>,
    #[serde(skip_serializing_if = "Option::is_none")]
    child_model: Option<&'a str>,
    id: ash_core::SessionId,
    project_id: ash_core::ProjectId,
    parent_id: Option<ash_core::SessionId>,
    root_id: ash_core::SessionId,
    selected_branch_id: BranchId,
    name: &'a str,
    title: Option<&'a str>,
    model: &'a str,
    archived: bool,
    created_at: &'a str,
    updated_at: &'a str,
    usage: crate::dto::Usage,
    queued: usize,
    child_count: u32,
    current_step: Option<&'a ash_app::StepPreview>,
    status: app::SessionStatus,
    active_started_at: Option<&'a str>,
    last_result: Option<ExecutionResult>,
}

#[derive(Serialize)]
struct SessionRead<'a> {
    #[serde(flatten)]
    session: SessionSummary<'a>,
    revision: String,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum AgentFinishResult {
    Stopped { reason: &'static str },
    Cancelled,
    Interrupted,
    Failed { text: &'static str, truncated: bool },
}

impl From<app::ExecutionOutcome> for AgentFinishResult {
    fn from(result: app::ExecutionOutcome) -> Self {
        match result {
            app::ExecutionOutcome::Done => Self::Stopped { reason: "end_turn" },
            app::ExecutionOutcome::MaxTokens => Self::Stopped {
                reason: "max_tokens",
            },
            app::ExecutionOutcome::Cancelled => Self::Cancelled,
            app::ExecutionOutcome::Interrupted => Self::Interrupted,
            app::ExecutionOutcome::Failed(info) => Self::Failed {
                text: info.public().1,
                truncated: false,
            },
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum StopReason {
    EndTurn,
    MaxTokens,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ExecutionResult {
    Stopped { reason: StopReason },
    Cancelled,
    Failed { text: &'static str, truncated: bool },
}

impl From<app::ExecutionResult> for ExecutionResult {
    fn from(result: app::ExecutionResult) -> Self {
        match result {
            app::ExecutionResult::Done => Self::Stopped {
                reason: StopReason::EndTurn,
            },
            app::ExecutionResult::MaxTokens => Self::Stopped {
                reason: StopReason::MaxTokens,
            },
            app::ExecutionResult::Cancelled => Self::Cancelled,
            app::ExecutionResult::Failed(info) => Self::Failed {
                text: info.public().1,
                truncated: false,
            },
        }
    }
}

impl<'a> From<&'a app::SessionSummary> for SessionSummary<'a> {
    fn from(value: &'a app::SessionSummary) -> Self {
        let session = &value.session;
        Self {
            worktree: value.worktree.as_ref(),
            child_model: value.child_model.as_deref(),
            id: session.id,
            project_id: session.project_id,
            parent_id: session.parent_id,
            root_id: session.root_id,
            selected_branch_id: session.selected_branch_id,
            name: &session.name,
            title: session.title.as_deref(),
            model: session.config.model.as_str(),
            archived: session.archived,
            created_at: &session.created_at,
            updated_at: &session.updated_at,
            usage: value.usage.into(),
            queued: value.queued,
            child_count: value.child_count,
            current_step: value.current_step.as_ref(),
            status: value.status,
            active_started_at: value.active_started_at.as_deref(),
            last_result: value.last_result.map(Into::into),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct SessionProjection<'a> {
    session: SessionSummary<'a>,
    revision: String,
}

impl<'a> From<&'a app::SessionSummary> for SessionProjection<'a> {
    fn from(value: &'a app::SessionSummary) -> Self {
        Self {
            session: value.into(),
            revision: value.session.revision.to_string(),
        }
    }
}

#[derive(Serialize)]
struct TextSessionState<'a> {
    #[serde(flatten)]
    summary: SessionProjection<'a>,
    members: Vec<SessionSummary<'a>>,
    tasks: &'a [app::TaskSummary],
}

#[derive(Serialize)]
struct Snapshot<'a> {
    #[serde(flatten)]
    head: WatchHead,
    live_items: Vec<LiveItem<'a>>,
    state: State<'a>,
}

#[derive(Serialize)]
struct State<'a> {
    #[serde(flatten)]
    session: Option<TextSessionState<'a>>,
    history_head: Option<String>,
    tail_closed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    tail_elapsed_ms: Option<u64>,
    queue: Queue<'a>,
    execution_id: Option<String>,
    held_input_ids: &'a [ItemId],
    retry: Option<Retry>,
}

#[derive(Serialize)]
struct Retry {
    attempt: u32,
    max_attempts: u32,
    error: RetryError,
}

#[derive(Serialize)]
struct RetryError {
    code: &'static str,
    message: &'static str,
}

impl From<app::RetryState> for Retry {
    fn from(value: app::RetryState) -> Self {
        let (code, message) = value.error.public();
        Self {
            attempt: value.attempt,
            max_attempts: value.max_attempts,
            error: RetryError { code, message },
        }
    }
}

fn execution_id(id: Option<app::ExecutionId>) -> Option<String> {
    id.map(|id| id.0.to_string())
}

impl<'a> From<&'a app::Snapshot> for Snapshot<'a> {
    fn from(snapshot: &'a app::Snapshot) -> Self {
        let base = &snapshot.baseline;
        Self {
            head: WatchHead::new(snapshot.watch_id, snapshot.seq),
            live_items: {
                let mut items =
                    base.live_reasoning
                        .iter()
                        .map(|item| (item.position, LiveItem::Reasoning(Reasoning::live(item))))
                        .chain(base.live_items.iter().map(|item| {
                            (item.item.position, LiveItem::Message(Message::live(item)))
                        }))
                        .chain(
                            base.live_tools
                                .iter()
                                .map(|tool| (tool.item.position, LiveItem::Tool(Tool::live(tool)))),
                        )
                        .chain(
                            base.live_summary.iter().map(|item| {
                                (item.position, LiveItem::Summary(Summary::from(item)))
                            }),
                        )
                        .collect::<Vec<_>>();
                items.sort_unstable_by_key(|(position, _)| *position);
                items.into_iter().map(|(_, item)| item).collect()
            },
            state: State {
                session: snapshot.summary.as_deref().map(|summary| TextSessionState {
                    summary: summary.into(),
                    members: snapshot
                        .members
                        .iter()
                        .map(|row| row.as_ref().into())
                        .collect(),
                    tasks: &snapshot.tasks,
                }),
                history_head: base.history_head.map(|p| p.to_string()),
                tail_closed: base.tail_closed,
                tail_elapsed_ms: snapshot.tail_elapsed_ms,
                queue: base.queue.as_ref().into(),
                execution_id: execution_id(base.execution_id),
                held_input_ids: &base.held_input_ids,
                retry: base.retry.map(Into::into),
            },
        }
    }
}

#[derive(Serialize)]
struct ErrorItem {
    id: ItemId,
    position: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    break_before: Option<bool>,
    kind: &'static str,
    code: &'static str,
    message: &'static str,
}

impl From<&app::ErrorItem> for ErrorItem {
    fn from(item: &app::ErrorItem) -> Self {
        let (code, message) = item.error.public();
        Self {
            id: item.id,
            position: item.position.to_string(),
            break_before: item.break_before.then_some(true),
            kind: "error",
            code,
            message,
        }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum LiveItem<'a> {
    Message(Message<'a>),
    Reasoning(Reasoning<'a>),
    Summary(Summary),
    Tool(Tool<'a>),
}

#[derive(Serialize)]
struct Context {
    kind: &'static str,
    id: ItemId,
    position: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    break_before: Option<bool>,
    text: String,
}

impl From<&app::ContextItem> for Context {
    fn from(item: &app::ContextItem) -> Self {
        use app::ContextChange;
        let labels = item
            .changes
            .iter()
            .map(|change| match change {
                ContextChange::InstructionsUpdated => "项目指令已更新",
                ContextChange::InstructionsRemoved => "项目指令已移除",
                ContextChange::SkillsUpdated => "技能已更新",
                ContextChange::McpUpdated => "MCP 服务已更新",
                ContextChange::EnvironmentUpdated => "运行环境已更新",
                ContextChange::TerminalUpdated => "终端配置已更新",
                ContextChange::ExtensionUpdated => "扩展上下文已更新",
            })
            .collect::<Vec<_>>();
        Self {
            kind: "context",
            id: item.id,
            position: item.position.to_string(),
            break_before: item.break_before.then_some(true),
            text: labels.join("，"),
        }
    }
}

#[derive(Serialize)]
struct Summary {
    kind: &'static str,
    id: ItemId,
    position: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    break_before: Option<bool>,
    phase: app::SummaryPhase,
    preview: &'static str,
}

impl From<&app::SummaryItem> for Summary {
    fn from(item: &app::SummaryItem) -> Self {
        Self {
            kind: "summary",
            id: item.id,
            position: item.position.to_string(),
            break_before: item.break_before.then_some(true),
            phase: item.phase,
            preview: item.preview(),
        }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum ToolPhase {
    Active(ActiveToolPhase),
    End(app::ToolEndPhase),
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ActiveToolPhase {
    Preparing,
    Running,
}

impl From<app::ActiveToolPhase> for ActiveToolPhase {
    fn from(phase: app::ActiveToolPhase) -> Self {
        match phase {
            app::ActiveToolPhase::Preparing => Self::Preparing,
            app::ActiveToolPhase::Running => Self::Running,
        }
    }
}

#[derive(Serialize)]
struct Tool<'a> {
    kind: &'static str,
    id: ItemId,
    position: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    break_before: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_tool_id: Option<ItemId>,
    call_id: &'a ash_core::ToolCallId,
    name: &'a str,
    phase: ToolPhase,
    preview: &'a str,
    resource: Option<crate::dto::ToolResource>,
}

impl<'a> Tool<'a> {
    fn new(item: &'a app::ToolItem, phase: ToolPhase) -> Self {
        Self {
            kind: "tool",
            id: item.id,
            position: item.position.to_string(),
            break_before: item.break_before.then_some(true),
            parent_tool_id: item.parent_tool_id,
            call_id: &item.call_id,
            name: &item.name,
            phase,
            preview: &item.preview,
            resource: None,
        }
    }
    fn live(tool: &'a app::LiveTool) -> Self {
        Self::new(&tool.item, ToolPhase::Active(tool.phase.into()))
    }
    fn confirmed(tool: &'a app::ConfirmedTool) -> Self {
        let mut item = Self::new(&tool.item, ToolPhase::End(tool.phase));
        item.resource = tool.resource.as_ref().map(Into::into);
        item
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ReasoningPhase {
    Running,
    Finished,
    Incomplete,
}

#[derive(Serialize)]
struct Reasoning<'a> {
    kind: &'static str,
    id: ItemId,
    position: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    break_before: Option<bool>,
    phase: ReasoningPhase,
    preview: &'a str,
    elapsed_seconds: u64,
}

impl<'a> Reasoning<'a> {
    fn new(item: &'a app::Reasoning, phase: ReasoningPhase) -> Self {
        Self {
            kind: "reasoning",
            id: item.id,
            position: item.position.to_string(),
            break_before: item.break_before.then_some(true),
            phase,
            preview: &item.preview,
            elapsed_seconds: item.elapsed_seconds,
        }
    }

    fn live(item: &'a app::Reasoning) -> Self {
        Self::new(item, ReasoningPhase::Running)
    }

    fn confirmed(row: &'a app::ConfirmedReasoning) -> Self {
        Self::new(
            &row.item,
            if row.incomplete {
                ReasoningPhase::Incomplete
            } else {
                ReasoningPhase::Finished
            },
        )
    }
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum Event<'a> {
    #[serde(rename = "message.started")]
    Started { item: Message<'a> },
    #[serde(rename = "message.updated")]
    Updated { item: Message<'a> },
    #[serde(rename = "message.delta")]
    Delta {
        item_id: ItemId,
        index: usize,
        from_bytes: usize,
        delta: &'a str,
    },
    #[serde(rename = "message.added")]
    Added { item: Message<'a> },
    #[serde(rename = "message.ended")]
    Ended { item: Message<'a> },
    #[serde(rename = "reasoning.started")]
    ReasoningStarted { item: Reasoning<'a> },
    #[serde(rename = "reasoning.progress")]
    ReasoningProgress {
        item_id: ItemId,
        preview: &'a str,
        elapsed_seconds: u64,
    },
    #[serde(rename = "reasoning.ended")]
    ReasoningEnded { item: Reasoning<'a> },
    #[serde(rename = "context.added")]
    ContextAdded { item: Context },
    #[serde(rename = "summary.started")]
    SummaryStarted { item: Summary },
    #[serde(rename = "summary.ended")]
    SummaryEnded { item: Summary },
    #[serde(rename = "tool.started")]
    ToolStarted { item: Tool<'a> },
    #[serde(rename = "tool.progress")]
    ToolProgress {
        item_id: ItemId,
        phase: ActiveToolPhase,
        preview: &'a str,
    },
    #[serde(rename = "tool.ended")]
    ToolEnded { item: Tool<'a> },
    #[serde(rename = "error.added")]
    ErrorAdded { item: ErrorItem },
    #[serde(rename = "queue.updated")]
    Queue { queue: Queue<'a> },
    #[serde(rename = "execution.updated")]
    Execution {
        execution_id: Option<String>,
        held_input_ids: &'a [ItemId],
        retry: Option<Retry>,
    },
    #[serde(rename = "session.updated")]
    Session(SessionProjection<'a>),
    #[serde(rename = "members.updated")]
    Members { members: Vec<SessionSummary<'a>> },
    #[serde(rename = "tasks.updated")]
    Tasks { tasks: &'a [app::TaskSummary] },
    #[serde(rename = "execution.elapsed")]
    ExecutionElapsed { elapsed_ms: u64 },
    #[serde(rename = "tail.updated")]
    Tail { closed: bool },
}

impl<'a> TryFrom<&'a app::Event> for Event<'a> {
    type Error = app::CloseReason;
    fn try_from(event: &'a app::Event) -> Result<Self, Self::Error> {
        Ok(match event {
            app::Event::MessageStarted(item) => Self::Started {
                item: Message::live(item),
            },
            app::Event::MessageUpdated(item) => Self::Updated {
                item: Message::live(item),
            },
            app::Event::MessageDelta {
                item_id,
                from_bytes,
                delta,
            } => Self::Delta {
                item_id: *item_id,
                index: 0,
                from_bytes: *from_bytes,
                delta,
            },
            app::Event::MessageAdded(item) => Self::Added {
                item: Message::confirmed(item),
            },
            app::Event::MessageEnded(item) => Self::Ended {
                item: Message::confirmed(item),
            },
            app::Event::ReasoningStarted(item) => Self::ReasoningStarted {
                item: Reasoning::live(item),
            },
            app::Event::ReasoningProgress(item) => Self::ReasoningProgress {
                item_id: item.id,
                preview: &item.preview,
                elapsed_seconds: item.elapsed_seconds,
            },
            app::Event::ReasoningEnded(item) => Self::ReasoningEnded {
                item: Reasoning::confirmed(item),
            },
            app::Event::ContextAdded(item) => Self::ContextAdded { item: item.into() },
            app::Event::SummaryStarted(item) => Self::SummaryStarted { item: item.into() },
            app::Event::SummaryEnded(item) => Self::SummaryEnded { item: item.into() },
            app::Event::ToolStarted(tool) => Self::ToolStarted {
                item: Tool::live(tool),
            },
            app::Event::ToolProgress(tool) => Self::ToolProgress {
                item_id: tool.item.id,
                phase: tool.phase.into(),
                preview: &tool.item.preview,
            },
            app::Event::ToolEnded(tool) => Self::ToolEnded {
                item: Tool::confirmed(tool),
            },
            app::Event::ErrorAdded(item) => Self::ErrorAdded { item: item.into() },
            app::Event::QueueUpdated(queue) => Self::Queue {
                queue: queue.as_ref().into(),
            },
            app::Event::ExecutionUpdated(id, held, retry) => Self::Execution {
                execution_id: execution_id(*id),
                held_input_ids: held,
                retry: retry.map(Into::into),
            },
            app::Event::TailUpdated(closed) => Self::Tail { closed: *closed },
            app::Event::ExecutionElapsed(elapsed_ms) => Self::ExecutionElapsed {
                elapsed_ms: *elapsed_ms,
            },
            // A result alone cannot stand in for session.updated's full summary and revision.
            app::Event::ExecutionFinished(_) => return Err(app::CloseReason::StorageUnavailable),
            app::Event::SessionUpdated(summary) => Self::Session(summary.as_ref().into()),
            app::Event::TasksUpdated(tasks) => Self::Tasks { tasks },
            app::Event::MembersUpdated(rows) => Self::Members {
                members: rows.iter().map(|row| row.as_ref().into()).collect(),
            },
        })
    }
}

#[derive(Serialize)]
struct Batch<E> {
    #[serde(flatten)]
    head: WatchHead,
    events: Vec<E>,
}

#[derive(Serialize)]
struct Notification<T> {
    jsonrpc: Version,
    method: &'static str,
    params: T,
}

fn notify(
    sender: &RpcSender,
    method: &'static str,
    params: impl Serialize,
) -> Result<(), AppError> {
    sender.try_emit(&Notification {
        jsonrpc: Version::V2,
        method,
        params,
    })
}

#[derive(Serialize)]
struct Closed {
    watch_id: String,
    reason: &'static str,
}

fn close(
    sender: &RpcSender,
    watch_id: app::WatchId,
    reason: app::CloseReason,
) -> Result<(), AppError> {
    let reason = match reason {
        app::CloseReason::Overloaded => "Overloaded",
        app::CloseReason::NotFound => "NotFound",
        app::CloseReason::Forbidden => "Forbidden",
        app::CloseReason::StorageUnavailable => "StorageUnavailable",
    };
    notify(
        sender,
        "watch.closed",
        Closed {
            watch_id: watch_id.0.to_string(),
            reason,
        },
    )
}

#[derive(Serialize)]
struct CatalogSnapshot<'a> {
    #[serde(flatten)]
    head: WatchHead,
    projects: &'a [ash_app::Project],
    sessions: Vec<SessionSummary<'a>>,
    bots: Vec<SessionProjection<'a>>,
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum CatalogEvent<'a> {
    #[serde(rename = "bots.updated")]
    BotsUpdated,
    #[serde(rename = "bot_sessions.updated")]
    BotSessionsUpdated {
        sessions: Vec<SessionProjection<'a>>,
        removed: &'a [ash_core::SessionId],
    },
    #[serde(rename = "schedules.updated")]
    SchedulesUpdated { bot_id: ash_core::SessionId },
    #[serde(rename = "archives.invalidated")]
    ArchivesInvalidated,
    #[serde(rename = "projects.updated")]
    ProjectsUpdated { projects: &'a [ash_app::Project] },
    #[serde(rename = "sessions.updated")]
    SessionsUpdated {
        sessions: Vec<SessionSummary<'a>>,
        removed: &'a [ash_core::SessionId],
    },
}

pub(super) enum Opening {
    Session(app::OpeningWatch),
    Catalog(app::OpeningCatalog),
}

impl Opening {
    pub(super) fn id(&self) -> app::WatchId {
        match self {
            Self::Session(watch) => watch.snapshot().watch_id,
            Self::Catalog(watch) => watch.snapshot().watch_id,
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
enum Open {
    Catalog,
    Session {
        session_id: ash_core::SessionId,
        branch_id: BranchId,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArchiveParams {
    after: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryParams {
    session_id: ash_core::SessionId,
    branch_id: BranchId,
    #[serde(default, deserialize_with = "supplied_position")]
    before: Option<String>,
    #[serde(default, deserialize_with = "supplied_position")]
    after: Option<String>,
    #[serde(default, deserialize_with = "supplied_cut")]
    through: Option<Option<String>>,
    limit: Option<usize>,
}

fn supplied_position<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    String::deserialize(de).map(Some)
}

fn supplied_cut<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(de).map(Some)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DetailParams {
    session_id: ash_core::SessionId,
    branch_id: BranchId,
    item_id: ItemId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CopySessionParams {
    anchor_item_id: Option<ItemId>,
    source_session_id: SessionId,
    session_id: SessionId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForkParams {
    branch_id: BranchId,
    anchor_item_id: ItemId,
    expected_head: String,
    input_item_id: ItemId,
    input: super::dto::Input,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnchorParams {
    session_id: SessionId,
    branch_id: BranchId,
    anchor_item_id: ItemId,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
enum Detail {
    Message {
        item_id: ItemId,
        #[serde(flatten)]
        detail: MessageDetail,
    },
    Reasoning {
        item_id: ItemId,
        text: String,
        elapsed_seconds: u64,
    },
    Summary {
        item_id: ItemId,
        result: Option<SummaryResult>,
    },
    Tool {
        item_id: ItemId,
        #[serde(flatten)]
        detail: ToolDetail,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
enum SummaryResult {
    Finished { text: String, covered: Covered },
    Failed { error: &'static str },
}

#[derive(Serialize)]
struct Covered {
    session_id: ash_core::SessionId,
    branch_id: BranchId,
    through: String,
}

fn position(p: Option<String>) -> Result<Option<app::Position>, jsonrpc_core::Error> {
    p.map(parse_position).transpose()
}

fn parse_position(value: String) -> Result<app::Position, jsonrpc_core::Error> {
    value
        .parse::<u64>()
        .ok()
        .and_then(app::Position::new)
        .ok_or_else(|| jsonrpc_core::Error::invalid_params("expected a positive decimal position"))
}

pub(super) async fn handle(
    app: &ash_app::App,
    method: &str,
    params: jsonrpc_core::Params,
) -> Result<(serde_json::Value, Option<Opening>), jsonrpc_core::Error> {
    match method {
        "project/create" => {
            let p: ProjectCreate = parse(params)?;
            let project = app
                .create_project(p.directory, p.name)
                .await
                .map_err(business)?;
            Ok((value(super::dto::Project::from(&project))?, None))
        }
        "project/rename" => {
            let p: ProjectRename = parse(params)?;
            let project = app
                .rename_project(p.project_id, p.name)
                .await
                .map_err(business)?;
            Ok((value(super::dto::Project::from(&project))?, None))
        }
        "project/remove" => {
            let p: ProjectParam = parse(params)?;
            app.remove_project(p.project_id).await.map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "project/reorder" => {
            let p: ProjectReorder = parse(params)?;
            app.reorder_project(p.project_id, p.before_project_id)
                .await
                .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "session/archived" => {
            let p: ArchiveParams = parse(params)?;
            let after = p
                .after
                .map(|cursor| {
                    cursor
                        .parse::<i64>()
                        .ok()
                        .filter(|after| *after > 0)
                        .ok_or_else(|| {
                            jsonrpc_core::Error::invalid_params("invalid archive cursor")
                        })
                })
                .transpose()?
                .unwrap_or(0);
            let page = app.archived(after).await.map_err(business)?;
            let sessions: Vec<_> = page
                .sessions
                .into_iter()
                .map(|session| {
                    serde_json::json!({
                        "id": session.id, "project_id": session.project_id, "title": session.title,
                        "name": session.name, "revision": session.revision.to_string(),
                    })
                })
                .collect();
            Ok((
                serde_json::json!({"sessions": sessions, "next": page.next.map(|next| next.to_string())}),
                None,
            ))
        }
        "session/delete" => {
            let p: Revision = parse(params)?;
            app.delete_session(p.session_id, revision(&p.expected_revision)?)
                .await
                .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "session/rename" => {
            let p: RenameSession = parse(params)?;
            app.rename_session(p.session_id, p.title, revision(&p.expected_revision)?)
                .await
                .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "session/archiveBatch" => {
            let p: ArchiveBatch = parse(params)?;
            let sessions = p
                .sessions
                .into_iter()
                .map(|target| {
                    Ok(ash_app::SessionArchiveTarget {
                        session_id: target.session_id,
                        expected_revision: revision(&target.expected_revision)?,
                    })
                })
                .collect::<Result<Vec<_>, jsonrpc_core::Error>>()?;
            app.archive_sessions(p.project_id, sessions)
                .await
                .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "session/setArchived" => {
            let p: Archive = parse(params)?;
            app.set_archived(p.session_id, p.archived, revision(&p.expected_revision)?)
                .await
                .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "session/read" => {
            let p: SessionParam = parse(params)?;
            let summary = app.read_session(p.session_id).await.map_err(business)?;
            Ok((
                value(SessionRead {
                    session: SessionSummary::from(summary.as_ref()),
                    revision: summary.session.revision.to_string(),
                })?,
                None,
            ))
        }
        "worktree/verify" => {
            let p: SessionParam = parse(params)?;
            app.verify_worktree(p.session_id).await.map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "worktree/unused" => {
            let p: ProjectParam = parse(params)?;
            Ok((
                value(app.unused_worktrees(p.project_id).await.map_err(business)?)?,
                None,
            ))
        }
        "worktree/remove" => {
            let p: super::RemoveWorktree = parse(params)?;
            app.remove_worktree(p.project_id, p.worktree_id, &p.branch)
                .await
                .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "terminal/list" => {
            let p: ProjectParam = parse(params)?;
            let tabs = app.terminals(p.project_id).await.map_err(business)?;
            Ok((
                value(
                    tabs.into_iter()
                        .map(super::dto::Terminal::from)
                        .collect::<Vec<_>>(),
                )?,
                None,
            ))
        }
        "terminal/create" => {
            let p: super::CreateTerminal = parse(params)?;
            let tab = app
                .create_terminal(p.project_id, p.terminal_id, p.session_id)
                .await
                .map_err(business)?;
            Ok((value(super::dto::Terminal::from(tab))?, None))
        }
        "terminal/stop" => {
            let p: TerminalParam = parse(params)?;
            app.stop_terminal(p.project_id, p.terminal_id)
                .await
                .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "model/list" => {
            let _: Empty = parse(params)?;
            Ok((value(app.list_models().await.map_err(business)?)?, None))
        }
        "model/defaults" => {
            let _: Empty = parse(params)?;
            Ok((value(app.model_defaults().await.map_err(business)?)?, None))
        }
        "model/setDefault" => {
            let p: DefaultModel = parse(params)?;
            app.set_default_model(p.model).await.map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "model/setChildDefault" => {
            let p: ChildDefaultModel = parse(params)?;
            app.set_child_default_model(p.model)
                .await
                .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "session/setChildModel" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct ChildModel {
                session_id: ash_core::SessionId,
                #[serde(deserialize_with = "Option::deserialize")]
                model: Option<String>,
                expected_revision: String,
            }
            let p: ChildModel = parse(params)?;
            app.set_child_model(p.session_id, p.model, revision(&p.expected_revision)?)
                .await
                .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "session/setModel" => {
            let p: SessionModel = parse(params)?;
            app.set_model(p.session_id, p.model, revision(&p.expected_revision)?)
                .await
                .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "session/start" => {
            let p: StartSessionParams = parse(params)?;
            let input = p.input.try_into().map_err(submission_error)?;
            let branch = app
                .start_session_with_options(
                    p.session_id,
                    p.project_id,
                    p.model,
                    p.input_item_id,
                    input,
                    SessionOptions {
                        git_branch: p.git_branch,
                        child_model: p.child_model,
                    },
                )
                .await
                .map_err(submission_error)?;
            let receipt = serde_json::json!({"session_id":p.session_id,"branch_id":branch,"input_item_id":p.input_item_id});
            Ok((receipt, None))
        }
        "session/cancel" => {
            let p: ExecutionTarget = parse(params)?;
            app.cancel(p.session_id, p.execution_id)
                .await
                .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "session/withdraw" => {
            let p: InputTarget = parse(params)?;
            let (input, mode) = app
                .withdraw(p.session_id, p.input_item_id)
                .await
                .map_err(submission_error)?;
            Ok((
                value(Withdrawal {
                    input: super::dto::Input::from(&input),
                    mode,
                })?,
                None,
            ))
        }
        "session/cancelInput" => {
            let p: HeldInputTarget = parse(params)?;
            app.cancel_input(p.session_id, p.execution_id, p.input_item_id)
                .await
                .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "session/stop" | "session/resume" => {
            let p: Root = parse(params)?;
            if method == "session/stop" {
                app.stop(p.root_id).await
            } else {
                app.resume(p.root_id).await
            }
            .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "session/create" => {
            let p: CreateSessionParams = parse(params)?;
            app.create_session_with_options(
                p.session_id,
                p.project_id,
                p.model,
                SessionOptions {
                    git_branch: p.git_branch,
                    child_model: p.child_model,
                },
            )
            .await
            .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "session/queue" => {
            let p: QueueRequest = parse(params)?;
            let after = queue_cursor(&p.after)
                .ok_or_else(|| jsonrpc_core::Error::invalid_params("invalid queue cursor"))?;
            let page = app
                .queue_page(
                    app::BranchScope {
                        session_id: p.session_id,
                        branch_id: p.branch_id,
                    },
                    after,
                    revision(&p.version)?,
                )
                .await
                .map_err(business)?;
            Ok((
                value(QueuePage {
                    version: page.version.to_string(),
                    entries: queue_entries(&page.entries),
                    next: queue_next(page.version, &page.entries, page.next),
                })?,
                None,
            ))
        }
        "session/promote" => {
            let p: Promote = parse(params)?;
            app.promote(p.branch_id, p.input_item_id, p.execution_id)
                .await
                .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "session/input" => {
            let p: AnchorParams = parse(params)?;
            let input = app
                .fork_input(
                    app::BranchScope {
                        session_id: p.session_id,
                        branch_id: p.branch_id,
                    },
                    p.anchor_item_id,
                )
                .await
                .map_err(business)?;
            Ok((value(super::dto::Input::from(&input))?, None))
        }
        "session/fork" => {
            let p: ForkParams = parse(params)?;
            let head = parse_position(p.expected_head)?;
            app.fork_send(
                p.branch_id,
                p.anchor_item_id,
                head,
                p.input_item_id,
                p.input.try_into().map_err(submission_error)?,
            )
            .await
            .map_err(submission_error)?;
            Ok((serde_json::Value::Null, None))
        }
        "session/send" => {
            let p: SendInputParams = parse(params)?;
            let input = p.input.try_into().map_err(submission_error)?;
            app.send(p.branch_id, p.input_item_id, input, p.mode)
                .await
                .map_err(submission_error)?;
            Ok((serde_json::Value::Null, None))
        }
        "watch/open" => match parse(params)? {
            Open::Catalog => {
                let opening = app.open_catalog().await.map_err(business)?;
                let snapshot = opening.snapshot();
                #[cfg(test)]
                let started = std::time::Instant::now();
                let result = value(CatalogSnapshot {
                    head: WatchHead::new(snapshot.watch_id, 0),
                    projects: &snapshot.projects,
                    bots: snapshot
                        .bots
                        .iter()
                        .map(|row| row.as_ref().into())
                        .collect(),
                    sessions: snapshot
                        .sessions
                        .iter()
                        .map(|row| row.as_ref().into())
                        .collect(),
                })?;
                #[cfg(test)]
                if snapshot.sessions.len() >= 10_000 {
                    eprintln!("catalog RPC value {:?}", started.elapsed());
                }
                Ok((result, Some(Opening::Catalog(opening))))
            }
            Open::Session {
                session_id,
                branch_id,
            } => {
                let opening = app
                    .watch_session(app::BranchScope {
                        session_id,
                        branch_id,
                    })
                    .await
                    .map_err(business)?;
                if opening.snapshot().summary.is_none() {
                    return Err(business(AppError::StorageUnavailable.into()));
                }
                Ok((
                    value(Snapshot::from(opening.snapshot()))?,
                    Some(Opening::Session(opening)),
                ))
            }
        },
        "session/compact" => {
            let p: Revision = parse(params)?;
            app.compact(p.session_id, revision(&p.expected_revision)?)
                .await
                .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "session/copy" => {
            let p: CopySessionParams = parse(params)?;
            app.copy_session(p.source_session_id, p.session_id, p.anchor_item_id)
                .await
                .map_err(business)?;
            Ok((serde_json::Value::Null, None))
        }
        "session/copyTarget" => {
            let p: AnchorParams = parse(params)?;
            let target = app
                .copy_target(
                    app::BranchScope {
                        session_id: p.session_id,
                        branch_id: p.branch_id,
                    },
                    p.anchor_item_id,
                )
                .await
                .map_err(business)?;
            Ok((value(target)?, None))
        }
        "session/itemDetail" => {
            let p: DetailParams = parse(params)?;
            let detail = app
                .item_detail(
                    app::BranchScope {
                        session_id: p.session_id,
                        branch_id: p.branch_id,
                    },
                    p.item_id,
                )
                .await
                .map_err(business)?
                .ok_or_else(|| {
                    jsonrpc_core::Error::invalid_params("item does not support detail")
                })?;
            let item_id = p.item_id;
            let detail = match detail {
                ItemDetail::Message(detail) => Detail::Message { item_id, detail },
                ItemDetail::Reasoning(detail) => Detail::Reasoning {
                    item_id,
                    text: detail.text,
                    elapsed_seconds: detail.elapsed_seconds,
                },
                ItemDetail::Summary(detail) => Detail::Summary {
                    item_id,
                    result: match detail {
                        SummaryDetail::Finished {
                            text,
                            scope,
                            through,
                        } => Some(SummaryResult::Finished {
                            text,
                            covered: Covered {
                                session_id: scope.session_id,
                                branch_id: scope.branch_id,
                                through: through.to_string(),
                            },
                        }),
                        SummaryDetail::Failed => Some(SummaryResult::Failed {
                            error: "Compaction failed",
                        }),
                        SummaryDetail::Empty => None,
                    },
                },
                ItemDetail::Tool(detail) => Detail::Tool { item_id, detail },
            };
            Ok((value(detail)?, None))
        }
        "session/history" => {
            let p: HistoryParams = parse(params)?;
            let direction = match (position(p.before)?, position(p.after)?) {
                (Some(_), Some(_)) => {
                    return Err(jsonrpc_core::Error::invalid_params(
                        "before and after are mutually exclusive",
                    ))
                }
                (Some(before), None) => HistoryDirection::Before(before),
                (None, Some(after)) => HistoryDirection::After(after),
                (None, None) => HistoryDirection::Recent,
            };
            let cut = match p.through {
                Some(through) => HistoryCut::Fixed(position(through)?),
                None => HistoryCut::Head,
            };
            let limit = p.limit.unwrap_or(HISTORY_PAGE_LIMIT);
            if !(1..=HISTORY_PAGE_LIMIT).contains(&limit) {
                return Err(jsonrpc_core::Error::invalid_params(
                    "limit must be between 1 and 50",
                ));
            }
            let page = app
                .history(
                    app::BranchScope {
                        session_id: p.session_id,
                        branch_id: p.branch_id,
                    },
                    HistoryRead {
                        cut,
                        direction,
                        limit,
                    },
                )
                .await
                .map_err(business)?;
            Ok((history_result(&page)?, None))
        }
        _ => Err(jsonrpc_core::Error::method_not_found()),
    }
}

/// Queue the single JSON-RPC open response on the same FIFO that will carry its
/// notifications. Do not call per child of a JSON-RPC batch; that dispatcher must
/// first enqueue the complete response envelope before handing off any receivers.
pub fn start(
    sender: &RpcSender,
    id: Id,
    opening: app::OpeningWatch,
) -> Result<Option<Pump>, AppError> {
    let result = value(Snapshot::from(opening.snapshot()));
    let ok = result.is_ok();
    let response = Output::from(result, id.clone(), Some(Version::V2));
    match sender.try_emit(&response) {
        Ok(()) if ok => Ok(Some(Pump::after_response(
            sender.clone(),
            Opening::Session(opening),
        ))),
        Ok(()) => Ok(None),
        Err(AppError::PayloadTooLarge) => {
            sender.try_emit(&Output::from(
                Err(business(AppError::PayloadTooLarge.into())),
                id,
                Some(Version::V2),
            ))?;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Run outside the request slot and stop with the connection. A connection FIFO
/// failure is returned to its owner; a typed App closure affects only this pump.
pub struct Pump {
    sender: RpcSender,
    watch: PumpWatch,
}

enum PumpWatch {
    Session(app::Watch),
    Catalog(app::Watch<app::CatalogEvent>),
}

impl Pump {
    pub(super) fn after_response(sender: RpcSender, opening: Opening) -> Self {
        let watch = match opening {
            Opening::Session(opening) => PumpWatch::Session(opening.start_after_snapshot()),
            Opening::Catalog(opening) => PumpWatch::Catalog(opening.start_after_snapshot()),
        };
        Self { sender, watch }
    }

    pub async fn run(self, connection_closed: &CancellationToken) -> Result<(), AppError> {
        match self.watch {
            PumpWatch::Session(watch) => {
                pump(&self.sender, connection_closed, watch, |sender, batch| {
                    let events = batch
                        .events
                        .iter()
                        .map(Event::try_from)
                        .collect::<Result<_, _>>();
                    emit_batch(
                        sender,
                        &batch,
                        events.map(|events| Batch {
                            head: WatchHead::new(batch.watch_id, batch.seq),
                            events,
                        }),
                    )
                })
                .await
            }
            PumpWatch::Catalog(watch) => {
                pump(&self.sender, connection_closed, watch, |sender, batch| {
                    let events = batch
                        .events
                        .iter()
                        .map(|event| match event {
                            app::CatalogEvent::BotsUpdated => CatalogEvent::BotsUpdated,
                            app::CatalogEvent::BotSessionsUpdated { sessions, removed } => {
                                CatalogEvent::BotSessionsUpdated {
                                    sessions: sessions
                                        .iter()
                                        .map(|row| row.as_ref().into())
                                        .collect(),
                                    removed,
                                }
                            }
                            app::CatalogEvent::SchedulesUpdated { bot_id } => {
                                CatalogEvent::SchedulesUpdated { bot_id: *bot_id }
                            }
                            app::CatalogEvent::ArchivesInvalidated => {
                                CatalogEvent::ArchivesInvalidated
                            }
                            app::CatalogEvent::ProjectsUpdated(projects) => {
                                CatalogEvent::ProjectsUpdated { projects }
                            }
                            app::CatalogEvent::SessionsUpdated { sessions, removed } => {
                                CatalogEvent::SessionsUpdated {
                                    sessions: sessions
                                        .iter()
                                        .map(|row| row.as_ref().into())
                                        .collect(),
                                    removed,
                                }
                            }
                        })
                        .collect();
                    emit_batch(
                        sender,
                        &batch,
                        Ok(Batch {
                            head: WatchHead::new(batch.watch_id, batch.seq),
                            events,
                        }),
                    )
                })
                .await
            }
        }
    }
}

async fn pump<E>(
    sender: &RpcSender,
    connection_closed: &CancellationToken,
    mut watch: app::Watch<E>,
    emit: impl Fn(&RpcSender, app::Batch<E>) -> Result<bool, AppError>,
) -> Result<(), AppError> {
    loop {
        let delivery = tokio::select! {
            biased;
            _ = connection_closed.cancelled() => return Ok(()),
            next = watch.recv() => next,
        };
        match delivery {
            None => return Ok(()),
            Some(app::Delivery::Closed { watch_id, reason }) => {
                return close(sender, watch_id, reason)
            }
            Some(app::Delivery::Batch(batch)) => {
                if !emit(sender, batch)? {
                    return Ok(());
                }
            }
        }
    }
}

fn emit_batch<E>(
    sender: &RpcSender,
    batch: &app::Batch<E>,
    params: Result<impl Serialize, app::CloseReason>,
) -> Result<bool, AppError> {
    let params = match params {
        Ok(params) => params,
        Err(reason) => {
            close(sender, batch.watch_id, reason)?;
            return Ok(false);
        }
    };
    match notify(sender, "watch.events", params) {
        Err(AppError::PayloadTooLarge) => {
            close(sender, batch.watch_id, app::CloseReason::Overloaded)?;
            Ok(false)
        }
        result => result.map(|()| true),
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum HistoryItem<'a> {
    Message(Message<'a>),
    Reasoning(Reasoning<'a>),
    Tool(Tool<'a>),
    Context(Context),
    Summary(Summary),
    Error(ErrorItem),
}

#[derive(Serialize)]
struct History<'a> {
    items: Vec<HistoryItem<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    elapsed_before: Vec<(String, u64)>,
    through: Option<String>,
    more: bool,
}

/// Project read results through exactly the same confirmed Item DTO as batches.
pub fn history_result(page: &HistoryPage) -> Result<serde_json::Value, jsonrpc_core::Error> {
    value(History {
        items: page
            .items
            .iter()
            .map(|item| match item {
                AppHistoryItem::Message(message) => {
                    HistoryItem::Message(Message::confirmed(message))
                }
                AppHistoryItem::Reasoning(row) => HistoryItem::Reasoning(Reasoning::confirmed(row)),
                AppHistoryItem::Tool(tool) => HistoryItem::Tool(Tool::confirmed(tool)),
                AppHistoryItem::Context(item) => HistoryItem::Context(item.into()),
                AppHistoryItem::Summary(item) => HistoryItem::Summary(item.into()),
                AppHistoryItem::Error(error) => HistoryItem::Error(error.into()),
            })
            .collect(),
        elapsed_before: page
            .elapsed_before
            .iter()
            .map(|(position, ms)| (position.to_string(), *ms))
            .collect(),
        through: page.through.map(|position| position.to_string()),
        more: page.more,
    })
}

#[cfg(test)]
#[path = "session_transport_tests.rs"]
mod tests;
