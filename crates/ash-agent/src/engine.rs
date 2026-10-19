use crate::{
    context::{context_bytes, estimate_request_tokens, estimate_tokens, needs_compaction},
    Agent,
};
use ash_core::{
    AppError, AshError, CancellationToken, Entry, EntryId, HistorySeq, Input, Item, ModelClient,
    ModelContext, ModelEvent, ModelRequest, ModelStream, ProtocolError, SessionId, StopReason,
    ToolCall, ToolCallId, ToolContext, ToolError, ToolOutput, ToolTimeout, TurnId, TurnKind,
    TurnResult, TurnStats,
};
use futures::{future::join_all, StreamExt};
use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot, Semaphore};

const MAX_AGENT_OUTPUT_BYTES: usize = 64 * 1024;
const AGENT_OUTPUT_TAIL_BYTES: usize = 16 * 1024;
const AGENT_OUTPUT_TRUNCATION_NOTICE: &str = "\n... tool output truncated ...\n";
const MAX_RETRIES: u32 = 5;
const RETRY_BASE: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(10);
const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const COMPACTION_SYSTEM_PROMPT: &str = "Summarize only the supplied conversation prefix. Preserve exact technical details, decisions and unresolved tasks. Do not answer it or infer retained later messages. Use the conversation's language.";

#[derive(Debug, Clone)]
pub enum Preview {
    Text {
        entry_id: EntryId,
        text: String,
    },
    Thought {
        entry_id: EntryId,
        text: String,
    },
    Retrying {
        entry_id: EntryId,
    },
    ToolStarted {
        entry_id: EntryId,
        id: ToolCallId,
        name: String,
        arguments: serde_json::Value,
    },
    ToolFinished {
        entry_id: EntryId,
        id: ToolCallId,
        result: Result<String, String>,
    },
    Context {
        entry_id: EntryId,
        tokens: u64,
        limit: u64,
    },
}
impl Preview {
    pub fn entry_id(&self) -> EntryId {
        match self {
            Self::Text { entry_id, .. }
            | Self::Thought { entry_id, .. }
            | Self::Retrying { entry_id }
            | Self::ToolStarted { entry_id, .. }
            | Self::ToolFinished { entry_id, .. }
            | Self::Context { entry_id, .. } => *entry_id,
        }
    }
}
#[derive(Debug, Clone)]
pub enum Commit {
    Output {
        items: Vec<Item>,
    },
    Summary {
        covered_through: HistorySeq,
        text: String,
    },
}
pub enum EngineEvent {
    Commit(CommitRequest),
    Preview { turn_id: TurnId, preview: Preview },
}
#[derive(Clone)]
pub struct Events {
    turn_id: TurnId,
    sender: mpsc::Sender<EngineEvent>,
}
impl Events {
    pub fn new(turn_id: TurnId, sender: mpsc::Sender<EngineEvent>) -> Self {
        Self { turn_id, sender }
    }
}
pub struct CommitRequest {
    pub turn_id: TurnId,
    pub entry_id: EntryId,
    pub content: Commit,
    pub usage: TurnStats,
    pub reply: oneshot::Sender<Result<Arc<Entry>, AshError>>,
}
/// One owner, one outstanding commit; finishing consumes the capability.
pub struct Committer {
    turn_id: TurnId,
    sender: mpsc::Sender<EngineEvent>,
}
impl Committer {
    pub fn new(turn_id: TurnId, sender: mpsc::Sender<EngineEvent>) -> Self {
        Self { turn_id, sender }
    }
    pub async fn commit(
        &mut self,
        entry_id: EntryId,
        content: Commit,
        usage: TurnStats,
    ) -> Result<Arc<Entry>, AshError> {
        let (reply, result) = oneshot::channel();
        self.sender
            .send(EngineEvent::Commit(CommitRequest {
                turn_id: self.turn_id,
                entry_id,
                content,
                usage,
                reply,
            }))
            .await
            .map_err(|_| AppError::StorageUnavailable)?;
        result.await.map_err(|_| AppError::StorageUnavailable)?
    }
    pub fn finish(self, result: TurnResult, usage: TurnStats) -> Outcome {
        Outcome {
            turn_id: self.turn_id,
            result,
            usage,
        }
    }
}
pub struct Outcome {
    pub turn_id: TurnId,
    pub result: TurnResult,
    pub usage: TurnStats,
}
pub struct Compaction {
    pub covered_through: HistorySeq,
    pub prefix: ModelContext,
    pub retained: ModelContext,
}
pub struct Context {
    pub model: ModelContext,
    pub compaction: Option<Compaction>,
}
#[derive(Clone)]
pub struct Limits {
    pub models: Arc<Semaphore>,
    pub tools: Arc<Semaphore>,
}

pub struct Execution {
    pub session_id: SessionId,
    pub kind: TurnKind,
    pub committer: Committer,
    pub events: Events,
    pub cancellation: CancellationToken,
    pub limits: Limits,
}

pub async fn run(
    model: Arc<dyn ModelClient>,
    agent: Agent,
    context: Context,
    execution: Execution,
) -> Outcome {
    let Execution {
        session_id,
        kind,
        committer,
        events,
        cancellation,
        limits,
    } = execution;
    let mut runner = Runner {
        model,
        agent,
        context,
        session_id,
        committer,
        events,
        cancellation,
        limits,
        usage: TurnStats::default(),
        entry_id: EntryId::new(),
    };
    let result = if kind == TurnKind::Compaction {
        runner
            .compact()
            .await
            .map(|_| TurnResult::Stopped(StopReason::EndTurn))
    } else {
        runner.run_loop().await
    };
    let result = match result {
        Ok(result) => result,
        Err(AshError::Cancelled) => TurnResult::Cancelled,
        Err(error) => TurnResult::Failed(error.to_string()),
    };
    runner.committer.finish(result, runner.usage)
}
struct Runner {
    model: Arc<dyn ModelClient>,
    agent: Agent,
    context: Context,
    session_id: SessionId,
    committer: Committer,
    events: Events,
    cancellation: CancellationToken,
    limits: Limits,
    usage: TurnStats,
    entry_id: EntryId,
}
impl Runner {
    fn request(&self) -> ModelRequest {
        ModelRequest {
            model: self.agent.model().clone(),
            session_id: Some(self.session_id),
            system: self.agent.system_prompt(),
            context: self.context.model.clone(),
            tools: self.agent.tool_definitions(),
            max_tokens: None,
        }
    }
    async fn run_loop(&mut self) -> Result<TurnResult, AshError> {
        loop {
            if self.cancellation.is_cancelled() {
                return Err(AshError::Cancelled);
            }
            self.entry_id = EntryId::new();
            let mut request = self.request();
            let mut tokens = request_tokens(self.model.as_ref(), request.view());
            if needs_compaction(tokens, self.agent.max_context_tokens())
                && self.context.compaction.is_some()
            {
                self.compact().await?;
                self.entry_id = EntryId::new();
                request = self.request();
                tokens = request_tokens(self.model.as_ref(), request.view());
            }
            send_event(
                &self.events,
                Preview::Context {
                    entry_id: self.entry_id,
                    tokens: tokens as u64,
                    limit: self.agent.max_context_tokens() as u64,
                },
            )
            .await;
            if tokens > self.agent.max_context_tokens() {
                return Err(AshError::Config(format!(
                    "context {tokens} exceeds model limit {}",
                    self.agent.max_context_tokens()
                )));
            }
            let response = self.call(request, Some(self.entry_id)).await?;
            match response {
                ModelResponse::Cancelled { .. } => return Err(AshError::Cancelled),
                ModelResponse::Failed { error, .. } => return Err(error.into()),
                ModelResponse::Truncated { content, .. } => {
                    self.output(content, false).await?;
                    return Ok(TurnResult::Truncated);
                }
                ModelResponse::Stopped {
                    content, reason, ..
                } => {
                    let tools = reason == StopReason::EndTurn && has_tool_calls(&content);
                    let yielded = self.output(content, tools).await?;
                    if self.cancellation.is_cancelled() {
                        return Err(AshError::Cancelled);
                    }
                    if yielded {
                        return Ok(TurnResult::Yielded);
                    }
                    if !tools {
                        return Ok(TurnResult::Stopped(reason));
                    }
                }
            }
        }
    }
    async fn call(
        &mut self,
        request: ModelRequest,
        preview: Option<EntryId>,
    ) -> Result<ModelResponse, AshError> {
        let prepared = self.model.prepare(request)?;
        for attempt in 0..=MAX_RETRIES {
            let permit = tokio::select! {
                _ = self.cancellation.cancelled() => return Err(AshError::Cancelled),
                permit = self.limits.models.acquire() => permit.map_err(|_| AppError::StorageUnavailable)?,
            };
            let response = match prepared.stream() {
                Ok(mut stream) => {
                    collect_response(
                        &mut stream,
                        preview.map(|id| (&self.events, id)),
                        &self.cancellation,
                    )
                    .await
                }
                Err(error) => ModelResponse::Failed {
                    error,
                    stats: TurnStats::default(),
                },
            };
            drop(permit);
            self.usage = self.usage.saturating_add(response.stats());
            let retry = matches!(&response,ModelResponse::Failed{ error,..} if retryable(error))
                || matches!(response, ModelResponse::Truncated { .. });
            if !retry || attempt == MAX_RETRIES {
                return Ok(response);
            }
            if let Some(entry_id) = preview {
                send_event(&self.events, Preview::Retrying { entry_id }).await;
            }
            tokio::select! {
                _ = self.cancellation.cancelled() => return Err(AshError::Cancelled),
                _ = tokio::time::sleep(retry_delay(attempt)) => {},
            }
        }
        Err(AshError::Config("model retry exhausted".into()))
    }
    async fn output(
        &mut self,
        content: Vec<ContentBlock>,
        execute: bool,
    ) -> Result<bool, AshError> {
        let mut ids = HashSet::new();
        if content
            .iter()
            .filter_map(|v| {
                if let ContentBlock::ToolCall { id, .. } = v {
                    Some(id)
                } else {
                    None
                }
            })
            .any(|id| !ids.insert(id))
        {
            return Err(ProtocolError::InvalidResponse(
                "duplicate tool call id in one Output".into(),
            )
            .into());
        }
        let mut calls = Vec::new();
        if execute {
            for batch in content.chunks(8) {
                calls.extend(
                    join_all(batch.iter().filter_map(|v| match v {
                        ContentBlock::ToolCall {
                            id,
                            name,
                            arguments,
                        } => Some(self.tool(id.clone(), name.clone(), arguments)),
                        _ => None,
                    }))
                    .await,
                );
            }
        }
        let mut calls = calls.into_iter();
        let items = content
            .into_iter()
            .filter_map(|v| v.into_item(&mut calls))
            .collect::<Vec<_>>();
        let yielded = items.iter().filter_map(Item::tool_call).any(|c| {
            c.result
                .as_ref()
                .is_ok_and(|v| v.turn_control == ash_core::TurnControl::Yield)
        });
        if !items.is_empty() {
            if serde_json::to_vec(&items)
                .map_err(|e| AshError::Storage(e.to_string()))?
                .len()
                > MAX_OUTPUT_BYTES
            {
                return Err(AppError::PayloadTooLarge.into());
            }
            self.committer
                .commit(
                    self.entry_id,
                    Commit::Output {
                        items: items.clone(),
                    },
                    self.usage,
                )
                .await?;
            self.agent.apply_items(&items)?;
            self.context
                .model
                .append_current(items.into_iter().map(Arc::new))?;
            if context_bytes(&self.context.model) > MAX_OUTPUT_BYTES {
                return Err(AppError::PayloadTooLarge.into());
            }
        }
        Ok(yielded)
    }
    async fn tool(&self, id: ToolCallId, name: String, raw: &str) -> ToolCall {
        let parsed = serde_json::from_str(raw)
            .map_err(|e| ToolError::Execution(format!("invalid tool arguments: {e}")));
        let arguments = parsed
            .as_ref()
            .cloned()
            .unwrap_or_else(|_| serde_json::json!({}));
        send_event(
            &self.events,
            Preview::ToolStarted {
                entry_id: self.entry_id,
                id: id.clone(),
                name: name.clone(),
                arguments: arguments.clone(),
            },
        )
        .await;
        let result = match parsed {
            Ok(arguments) => self.execute_tool(&id, &name, arguments).await,
            Err(error) => Err(error),
        };
        let result = limit_tool_result(result).map_err(|e| e.to_string());
        send_event(
            &self.events,
            Preview::ToolFinished {
                entry_id: self.entry_id,
                id: id.clone(),
                result: result
                    .as_ref()
                    .map(|v| v.display_text())
                    .map_err(Clone::clone),
            },
        )
        .await;
        ToolCall {
            id,
            name,
            arguments,
            result,
        }
    }
    async fn execute_tool(
        &self,
        id: &ToolCallId,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let tool = self
            .agent
            .tools()
            .find(|tool| tool.name() == name)
            .ok_or_else(|| ToolError::Execution(format!("unknown tool: {name}")))?;
        let timeout = match tool.timeout() {
            ToolTimeout::Session => Some(self.agent.tool_timeout()),
            ToolTimeout::Disabled => None,
        };
        let context = ToolContext {
            session_id: self.session_id,
            turn_id: self.committer.turn_id,
            entry_id: self.entry_id,
            tool_call_id: id.clone(),
            cancellation: self.cancellation.clone(),
            deadline: timeout.map(|d| Instant::now() + d),
        };
        context
            .run(async {
                let _permit = if matches!(
                    name,
                    "wait_agent" | "message" | "agent" | "agent_status" | "remove_agent"
                ) {
                    None
                } else {
                    Some(
                        self.limits
                            .tools
                            .acquire()
                            .await
                            .map_err(|_| ToolError::Cancelled)?,
                    )
                };
                let output = tool.execute(context.clone(), arguments).await?;
                self.agent.validate_output(&output)?;
                Ok(output)
            })
            .await?
    }
    async fn compact(&mut self) -> Result<(), AshError> {
        let plan = self
            .context
            .compaction
            .take()
            .ok_or_else(|| AshError::Config("no complete history prefix to compact".into()))?;
        let prompt = plan
            .prefix
            .compact_prompt()
            .map_err(|e| AshError::Config(e.to_string()))?
            .ok_or_else(|| AshError::Config("no history to compact".into()))?;
        if estimate_tokens(&prompt) > self.agent.max_context_tokens() {
            return Err(AppError::PayloadTooLarge.into());
        }
        let request = ModelRequest {
            model: self.agent.model().clone(),
            session_id: Some(self.session_id),
            system: Some(COMPACTION_SYSTEM_PROMPT.into()),
            context: ModelContext::default().with_current(Input::user(prompt), Vec::new()),
            tools: Vec::new(),
            max_tokens: None,
        };
        let response = self.call(request, None).await?;
        let text = summary_text(response)?;
        self.committer
            .commit(
                self.entry_id,
                Commit::Summary {
                    covered_through: plan.covered_through,
                    text: text.clone(),
                },
                self.usage,
            )
            .await?;
        self.context.model = plan.retained.with_summary(text);
        Ok(())
    }
}
fn request_tokens(model: &dyn ModelClient, request: ash_core::ModelRequestRef<'_>) -> usize {
    model
        .estimate_request_tokens(request)
        .unwrap_or_else(|| estimate_request_tokens(request.system, request.context, request.tools))
}
fn summary_text(response: ModelResponse) -> Result<String, AshError> {
    match response {
        ModelResponse::Stopped {
            content,
            reason: StopReason::EndTurn,
            ..
        } if !has_tool_calls(&content) => {
            let text = content
                .into_iter()
                .filter_map(|v| {
                    if let ContentBlock::Text(t) = v {
                        Some(t)
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            if text.trim().is_empty() {
                Err(ProtocolError::InvalidResponse("empty summary".into()).into())
            } else {
                Ok(text)
            }
        }
        ModelResponse::Failed { error, .. } => Err(error.into()),
        ModelResponse::Cancelled { .. } => Err(AshError::Cancelled),
        _ => Err(ProtocolError::InvalidResponse("incomplete compaction response".into()).into()),
    }
}
#[derive(Clone, Debug)]
enum ContentBlock {
    Continuation(ash_core::Continuation),
    Text(String),
    Thought {
        text: String,
        elapsed_seconds: u64,
    },
    ToolCall {
        id: ToolCallId,
        name: String,
        arguments: String,
    },
}

impl ContentBlock {
    fn into_item(self, tools: &mut impl Iterator<Item = ToolCall>) -> Option<Item> {
        match self {
            Self::Continuation(data) => Some(Item::Continuation(data)),
            Self::Text(text) => Some(Item::Text(text)),
            Self::Thought {
                text,
                elapsed_seconds,
            } => Some(Item::Thought {
                text,
                elapsed_seconds,
            }),
            Self::ToolCall { .. } => tools.next().map(Item::ToolCall),
        }
    }
}

enum ModelResponse {
    Stopped {
        content: Vec<ContentBlock>,
        reason: StopReason,
        stats: TurnStats,
    },
    Truncated {
        content: Vec<ContentBlock>,
        stats: TurnStats,
    },
    Cancelled {
        stats: TurnStats,
    },
    Failed {
        error: ProtocolError,
        stats: TurnStats,
    },
}

impl ModelResponse {
    const fn stats(&self) -> TurnStats {
        match self {
            Self::Stopped { stats, .. }
            | Self::Truncated { stats, .. }
            | Self::Cancelled { stats }
            | Self::Failed { stats, .. } => *stats,
        }
    }
}

async fn collect_response(
    stream: &mut ModelStream,
    events: Option<(&Events, EntryId)>,
    cancellation: &CancellationToken,
) -> ModelResponse {
    let mut accumulator = ResponseAccumulator::new();
    let mut bytes = 0usize;
    loop {
        let next = tokio::select! {
            biased;
            () = cancellation.cancelled() => return accumulator.finish(ResponseEnd::Cancelled),
            next = stream.next() => next,
        };
        let Some(item) = next else {
            return accumulator.finish(ResponseEnd::Eof);
        };
        match item {
            Ok(ModelEvent::Stop(reason)) => {
                return accumulator.finish(ResponseEnd::Stopped(reason));
            }
            Ok(item) => {
                bytes = bytes.saturating_add(match &item {
                    ModelEvent::Text(t) | ModelEvent::Reasoning(t) => t.len(),
                    ModelEvent::ToolCall {
                        arguments, name, ..
                    } => arguments.len() + name.len(),
                    ModelEvent::Continuation(v) => v.data.to_string().len(),
                    _ => 0,
                });
                if bytes > MAX_OUTPUT_BYTES {
                    return accumulator.finish(ResponseEnd::Failed(
                        ProtocolError::InvalidResponse("model output limit exceeded".into()),
                    ));
                }
                accumulator.apply(events, item).await;
            }
            Err(error) => return accumulator.finish(ResponseEnd::Failed(error)),
        }
    }
}

enum ResponseEnd {
    Stopped(StopReason),
    Eof,
    Cancelled,
    Failed(ProtocolError),
}

struct ResponseAccumulator {
    content: Vec<ContentBlock>,
    thought_started_at: Option<Instant>,
    first_output_at: Option<Instant>,
    input_tokens: u64,
    output_tokens: u64,
}

impl ResponseAccumulator {
    fn new() -> Self {
        Self {
            content: Vec::new(),
            thought_started_at: None,
            first_output_at: None,
            input_tokens: 0,
            output_tokens: 0,
        }
    }

    async fn apply(&mut self, events: Option<(&Events, EntryId)>, event: ModelEvent) {
        match event {
            ModelEvent::Continuation(data) => {
                self.finish_thought();
                self.content.push(ContentBlock::Continuation(data));
            }
            ModelEvent::Text(text) => {
                self.first_output_at.get_or_insert_with(Instant::now);
                self.finish_thought();
                match self.content.last_mut() {
                    Some(ContentBlock::Text(existing)) => existing.push_str(&text),
                    _ => self.content.push(ContentBlock::Text(text.clone())),
                }
                if let Some((events, entry_id)) = events {
                    send_event(events, Preview::Text { entry_id, text }).await;
                }
            }
            ModelEvent::Reasoning(text) => {
                self.first_output_at.get_or_insert_with(Instant::now);
                match self.content.last_mut() {
                    Some(ContentBlock::Thought { text: existing, .. }) => existing.push_str(&text),
                    _ => {
                        self.thought_started_at = Some(Instant::now());
                        self.content.push(ContentBlock::Thought {
                            text: text.clone(),
                            elapsed_seconds: 0,
                        });
                    }
                }
                if let Some((events, entry_id)) = events {
                    send_event(events, Preview::Thought { entry_id, text }).await;
                }
            }
            ModelEvent::ToolCall {
                id,
                name,
                arguments,
            } => {
                self.first_output_at.get_or_insert_with(Instant::now);
                self.finish_thought();
                self.content.push(ContentBlock::ToolCall {
                    id,
                    name,
                    arguments,
                });
            }
            ModelEvent::Usage {
                input_tokens,
                output_tokens,
            } => {
                self.input_tokens = self.input_tokens.max(input_tokens);
                self.output_tokens = self.output_tokens.max(output_tokens);
            }
            ModelEvent::Stop(_) => {}
        }
    }

    fn finish(mut self, end: ResponseEnd) -> ModelResponse {
        self.finish_thought();
        let stats = self.stats();
        match end {
            ResponseEnd::Cancelled => ModelResponse::Cancelled { stats },
            ResponseEnd::Failed(error) => ModelResponse::Failed { error, stats },
            ResponseEnd::Stopped(reason) => ModelResponse::Stopped {
                content: self.content,
                reason,
                stats,
            },
            ResponseEnd::Eof => {
                self.content
                    .retain(|block| !matches!(block, ContentBlock::ToolCall { .. }));
                ModelResponse::Truncated {
                    content: self.content,
                    stats,
                }
            }
        }
    }

    fn stats(&self) -> TurnStats {
        TurnStats {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            generation_ms: elapsed_generation_ms(self.first_output_at),
        }
    }

    fn finish_thought(&mut self) {
        let Some(started) = self.thought_started_at.take() else {
            return;
        };
        if let Some(ContentBlock::Thought {
            elapsed_seconds, ..
        }) = self.content.last_mut()
        {
            *elapsed_seconds = started.elapsed().as_secs();
        }
    }
}

fn has_tool_calls(content: &[ContentBlock]) -> bool {
    content
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolCall { .. }))
}

async fn send_event(events: &Events, event: Preview) {
    if let Err(error) = events
        .sender
        .send(EngineEvent::Preview {
            turn_id: events.turn_id,
            preview: event,
        })
        .await
    {
        tracing::warn!(%error, "dropping session event: receiver closed");
    }
}

fn elapsed_generation_ms(first_output_at: Option<Instant>) -> u64 {
    first_output_at.map_or(0, |started| started.elapsed().as_millis() as u64)
}

const fn retryable(error: &ProtocolError) -> bool {
    matches!(
        error,
        ProtocolError::Request(_) | ProtocolError::RateLimited { .. }
    ) || matches!(
        error,
        ProtocolError::Upstream {
            status: 500 | 502 | 503 | 504 | 520..=524 | 529,
            ..
        }
    )
}

fn retry_delay(attempt: u32) -> Duration {
    (RETRY_BASE * (1 << attempt)).min(RETRY_MAX)
}

fn limit_tool_result(result: Result<ToolOutput, ToolError>) -> Result<ToolOutput, ToolError> {
    match result {
        Ok(mut output) => {
            output.text = limit_tool_output(output.text);
            Ok(output)
        }
        Err(ToolError::Execution(output)) => Err(ToolError::Execution(limit_tool_output(output))),
        Err(ToolError::CommandFailed { status, output }) => Err(ToolError::CommandFailed {
            status,
            output: limit_tool_output(output),
        }),
        Err(error) => Err(error),
    }
}

fn limit_tool_output(output: String) -> String {
    if output.len() <= MAX_AGENT_OUTPUT_BYTES {
        return output;
    }
    let mut head_end =
        MAX_AGENT_OUTPUT_BYTES - AGENT_OUTPUT_TRUNCATION_NOTICE.len() - AGENT_OUTPUT_TAIL_BYTES;
    while !output.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = output.len() - AGENT_OUTPUT_TAIL_BYTES;
    while !output.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    format!(
        "{}{}{}",
        &output[..head_end],
        AGENT_OUTPUT_TRUNCATION_NOTICE,
        &output[tail_start..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Fake {
        calls: Arc<AtomicUsize>,
        duplicate: bool,
    }
    impl ModelClient for Fake {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut events = vec![Ok(ModelEvent::ToolCall {
                id: ToolCallId::from_provider("same"),
                name: "effect".into(),
                arguments: "{}".into(),
            })];
            if self.duplicate {
                events.push(Ok(ModelEvent::ToolCall {
                    id: ToolCallId::from_provider("same"),
                    name: "effect".into(),
                    arguments: "{}".into(),
                }));
            }
            events.push(Ok(ModelEvent::Stop(StopReason::EndTurn)));
            Ok(Box::pin(futures::stream::iter(events)))
        }
    }
    fn execution(
        duplicate: bool,
    ) -> (
        tokio::task::JoinHandle<Outcome>,
        mpsc::Receiver<EngineEvent>,
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
    ) {
        let calls = Arc::new(AtomicUsize::new(0));
        let effects = Arc::new(AtomicUsize::new(0));
        let effect = effects.clone();
        let tool = ash_core::define_tool("effect", "effect", move |_, _: serde_json::Value| {
            let effect = effect.clone();
            async move {
                effect.fetch_add(1, Ordering::SeqCst);
                Ok::<_, ToolError>("done")
            }
        })
        .unwrap();
        let agent = Agent::new(ash_core::ModelId::new("test"), vec![tool]);
        let context = Context {
            model: ModelContext::default().with_current(Input::user("input"), Vec::new()),
            compaction: None,
        };
        let (sender, receiver) = mpsc::channel(64);
        let id = TurnId::new();
        let committer = Committer::new(id, sender.clone());
        let events = Events::new(id, sender);
        let model = Arc::new(Fake {
            calls: calls.clone(),
            duplicate,
        });
        let task = tokio::spawn(run(
            model,
            agent,
            context,
            Execution {
                session_id: SessionId::new(),
                kind: TurnKind::Input,
                committer,
                events,
                cancellation: CancellationToken::new(),
                limits: Limits {
                    models: Arc::new(Semaphore::new(1)),
                    tools: Arc::new(Semaphore::new(1)),
                },
            },
        ));
        (task, receiver, calls, effects)
    }
    #[tokio::test]
    async fn duplicate_tool_ids_fail_before_executing_effects() {
        let (task, mut events, calls, effects) = execution(true);
        while events.recv().await.is_some() {}
        let outcome = task.await.unwrap();
        assert!(matches!(outcome.result, TurnResult::Failed(_)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(effects.load(Ordering::SeqCst), 0);
    }
    #[tokio::test]
    async fn rejected_commit_prevents_the_next_model_call() {
        let (task, mut events, calls, effects) = execution(false);
        while let Some(event) = events.recv().await {
            if let EngineEvent::Commit(request) = event {
                assert_eq!(calls.load(Ordering::SeqCst), 1);
                assert_eq!(effects.load(Ordering::SeqCst), 1);
                request
                    .reply
                    .send(Err(AppError::StorageUnavailable.into()))
                    .unwrap();
                break;
            }
        }
        let outcome = task.await.unwrap();
        assert!(matches!(outcome.result, TurnResult::Failed(_)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
