use crate::{
    context::{context_bytes, estimate_request_tokens, needs_compaction},
    Agent,
};
use ash_core::{
    AppError, AshError, CancellationToken, Input, Message, MessageId, MessageKind, MessageResult,
    ModelClient, ModelContext, ModelEvent, ModelRequest, ModelStream, Part, PartBody, PartId,
    PreparedModelRequest, ProtocolError, ProviderData, SessionId, StopReason, ToolContext,
    ToolError, ToolOutput, ToolProgress, ToolTimeout, Usage,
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
const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_mins(2);
const RETRY_BASE: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(10);
const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const COMPACTION_SYSTEM_PROMPT: &str = "Summarize only the supplied conversation prefix. Preserve exact technical details, decisions and unresolved tasks. Do not answer it or infer retained later messages. Use the conversation's language.";

pub enum EngineEvent {
    Commit(CommitRequest),
    Tail {
        message_id: MessageId,
        parts: Vec<Part>,
        usage: Usage,
    },
    Tool {
        message_id: MessageId,
        part: Box<Part>,
    },
}
#[derive(Clone)]
pub struct Events {
    message_id: MessageId,
    route: String,
    sender: mpsc::Sender<EngineEvent>,
}
impl Events {
    pub fn new(message_id: MessageId, route: String, sender: mpsc::Sender<EngineEvent>) -> Self {
        Self {
            message_id,
            route,
            sender,
        }
    }
    async fn tail(&self, parts: Vec<Part>, usage: Usage) {
        let _ = self
            .sender
            .send(EngineEvent::Tail {
                message_id: self.message_id,
                parts,
                usage,
            })
            .await;
    }
    async fn tool(&self, part: Part) {
        let _ = self
            .sender
            .send(EngineEvent::Tool {
                message_id: self.message_id,
                part: Box::new(part),
            })
            .await;
    }
}
pub struct CommitRequest {
    pub message_id: MessageId,
    pub parts: Vec<Part>,
    pub usage: Usage,
    pub reply: oneshot::Sender<Result<Arc<Message>, AshError>>,
}
/// One owner, one outstanding commit; finishing consumes the capability.
pub struct Committer {
    message_id: MessageId,
    sender: mpsc::Sender<EngineEvent>,
}
impl Committer {
    pub fn new(message_id: MessageId, sender: mpsc::Sender<EngineEvent>) -> Self {
        Self { message_id, sender }
    }
    pub async fn commit(
        &mut self,
        parts: Vec<Part>,
        usage: Usage,
    ) -> Result<Arc<Message>, AshError> {
        let (reply, result) = oneshot::channel();
        self.sender
            .send(EngineEvent::Commit(CommitRequest {
                message_id: self.message_id,
                parts,
                usage,
                reply,
            }))
            .await
            .map_err(|_| AppError::StorageUnavailable)?;
        result.await.map_err(|_| AppError::StorageUnavailable)?
    }
    pub fn finish(self, result: MessageResult, usage: Usage) -> Outcome {
        Outcome {
            message_id: self.message_id,
            result,
            usage,
        }
    }
}
pub struct Outcome {
    pub message_id: MessageId,
    pub result: MessageResult,
    pub usage: Usage,
}
pub struct Compaction {
    pub covered_through: MessageId,
    pub prefix: ModelContext,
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
    pub kind: MessageKind,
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
        usage: Usage::default(),
    };
    let result = if kind == MessageKind::Compaction {
        runner
            .compact()
            .await
            .map(|_| MessageResult::Stopped(StopReason::EndTurn))
    } else {
        runner.run_loop().await
    };
    let result = match result {
        Ok(result) => result,
        Err(AshError::Cancelled) => MessageResult::Cancelled,
        Err(error) => MessageResult::Failed(error.to_string()),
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
    usage: Usage,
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
    async fn run_loop(&mut self) -> Result<MessageResult, AshError> {
        let model = self.model.clone();
        loop {
            if self.cancellation.is_cancelled() {
                return Err(AshError::Cancelled);
            }
            let (mut prepared, mut tokens) = prepare_request(model.as_ref(), self.request())?;
            if needs_compaction(tokens, self.agent.max_context_tokens())
                && self.context.compaction.is_some()
            {
                drop(prepared);
                self.compact().await?;
                (prepared, tokens) = prepare_request(model.as_ref(), self.request())?;
            }
            if tokens > self.agent.max_context_tokens() {
                return Err(AshError::Config(format!(
                    "context {tokens} exceeds model limit {}",
                    self.agent.max_context_tokens()
                )));
            }
            match self.call(prepared, true).await? {
                ModelResponse::Cancelled { .. } => return Err(AshError::Cancelled),
                ModelResponse::Failed { error, .. } => return Err(error.into()),
                ModelResponse::Truncated { content, .. } => {
                    self.output(content, false).await?;
                    return Ok(MessageResult::Truncated);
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
                        return Ok(MessageResult::Yielded);
                    }
                    if !tools {
                        return Ok(MessageResult::Stopped(reason));
                    }
                }
            }
        }
    }
    async fn call(
        &mut self,
        prepared: PreparedModelRequest<'_>,
        stream_tail: bool,
    ) -> Result<ModelResponse, AshError> {
        let mut attempt = 0;
        loop {
            if stream_tail {
                self.events.tail(Vec::new(), self.usage).await;
            }
            let permit = tokio::select! {
                _ = self.cancellation.cancelled() => return Err(AshError::Cancelled),
                permit = self.limits.models.acquire() => permit.map_err(|_| AppError::StorageUnavailable)?,
            };
            let response = match prepared.stream() {
                Ok(mut stream) => {
                    collect_response(
                        &mut stream,
                        stream_tail.then_some(&self.events),
                        self.usage,
                        &self.cancellation,
                    )
                    .await
                }
                Err(error) => ModelResponse::Failed {
                    error,
                    stats: Usage::default(),
                },
            };
            drop(permit);
            self.usage = self.usage.saturating_add(response.stats());
            if !should_retry(&response) || attempt == MAX_RETRIES {
                return Ok(response);
            }
            if stream_tail {
                self.events.tail(Vec::new(), self.usage).await;
            }
            tokio::select! {
                _ = self.cancellation.cancelled() => return Err(AshError::Cancelled),
                _ = tokio::time::sleep(retry_delay(attempt)) => {},
            }
            attempt += 1;
        }
    }
    async fn output(&mut self, mut parts: Vec<Part>, execute: bool) -> Result<bool, AshError> {
        reject_duplicate_tool_calls(&parts)?;
        if execute {
            self.execute_tool_batches(&mut parts).await;
        } else {
            parts.retain(Part::is_confirmable);
        }
        let yielded = tool_calls_yielded(&parts);
        self.confirm_parts(parts).await?;
        Ok(yielded)
    }
    async fn execute_tool_batches(&self, parts: &mut [Part]) {
        for batch in parts.chunks_mut(8) {
            let completed = join_all(
                batch
                    .iter()
                    .filter(|part| matches!(part.body, PartBody::Tool { .. }))
                    .map(|part| self.tool(part)),
            )
            .await;
            for part in completed {
                if let Some(target) = batch.iter_mut().find(|candidate| candidate.id == part.id) {
                    *target = part;
                }
            }
        }
    }
    async fn confirm_parts(&mut self, parts: Vec<Part>) -> Result<(), AshError> {
        if parts.is_empty() {
            return Ok(());
        }
        if parts
            .iter()
            .map(Part::byte_len)
            .fold(0usize, usize::saturating_add)
            > MAX_OUTPUT_BYTES
        {
            return Err(AppError::PayloadTooLarge.into());
        }
        let items = parts
            .iter()
            .flat_map(|part| {
                let (protocol, model) = part
                    .provider
                    .as_ref()
                    .map(|data| (data.protocol.as_str(), data.model.as_str()))
                    .unwrap_or(("", ""));
                part.model_items(&self.events.route, protocol, model)
            })
            .collect::<Vec<_>>();
        self.committer.commit(parts, self.usage).await?;
        self.agent.apply_items(&items)?;
        self.context
            .model
            .append_current(items.into_iter().map(Arc::new))?;
        if context_bytes(&self.context.model) > MAX_OUTPUT_BYTES {
            return Err(AppError::PayloadTooLarge.into());
        }
        Ok(())
    }
    async fn tool(&self, part: &Part) -> Part {
        let mut part = part.clone();
        let PartBody::Tool { name, progress, .. } = &mut part.body else {
            return part;
        };
        let ToolProgress::Preparing { input_text } = progress else {
            return part;
        };
        let parsed = serde_json::from_str(input_text)
            .map_err(|e| ToolError::Execution(format!("invalid tool arguments: {e}")));
        let input = parsed
            .as_ref()
            .cloned()
            .unwrap_or_else(|_| serde_json::json!({}));
        let name = name.clone();
        *progress = ToolProgress::Running {
            input: input.clone(),
        };
        self.events.tool(part.clone()).await;
        let result = match parsed {
            Ok(arguments) => self.execute_tool(part.id, &name, arguments).await,
            Err(error) => Err(error),
        };
        let result = limit_tool_result(result).map_err(|e| e.to_string());
        let PartBody::Tool { progress, .. } = &mut part.body else {
            return part;
        };
        *progress = ToolProgress::Finished { input, result };
        self.events.tool(part.clone()).await;
        part
    }
    async fn execute_tool(
        &self,
        part_id: PartId,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let tool = self
            .agent
            .tools()
            .find(|tool| tool.name() == name)
            .ok_or_else(|| ToolError::Execution(format!("unknown tool: {name}")))?;
        let timeout = match tool.timeout() {
            ToolTimeout::Default => Some(DEFAULT_TOOL_TIMEOUT),
            ToolTimeout::Disabled => None,
        };
        let context = ToolContext {
            session_id: self.session_id,
            message_id: self.committer.message_id,
            part_id,
            cancellation: self.cancellation.clone(),
            deadline: timeout.map(|d| Instant::now() + d),
        };
        context
            .run(async {
                let _permit = if tool.acquires_tool_permit() {
                    Some(
                        self.limits
                            .tools
                            .acquire()
                            .await
                            .map_err(|_| ToolError::Cancelled)?,
                    )
                } else {
                    None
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
        let model = self.model.clone();
        let (prepared, tokens) = prepare_request(
            model.as_ref(),
            ModelRequest {
                model: self.agent.model().clone(),
                session_id: Some(self.session_id),
                system: Some(COMPACTION_SYSTEM_PROMPT.into()),
                context: ModelContext::default().with_current(Input::user(prompt), Vec::new()),
                tools: Vec::new(),
                max_tokens: None,
            },
        )?;
        if tokens > self.agent.max_context_tokens() {
            return Err(AppError::PayloadTooLarge.into());
        }
        let response = self.call(prepared, false).await?;
        let text = summary_text(response)?;
        self.committer
            .commit(
                vec![Part::new(PartBody::Summary {
                    covered_through: plan.covered_through,
                    text: text.clone(),
                })],
                self.usage,
            )
            .await?;
        self.context
            .model
            .compact(plan.prefix.history().len(), text)?;
        Ok(())
    }
}
fn prepare_request(
    model: &dyn ModelClient,
    request: ModelRequest,
) -> Result<(PreparedModelRequest<'_>, usize), ProtocolError> {
    let fallback =
        estimate_request_tokens(request.system.as_deref(), &request.context, &request.tools);
    let prepared = model.prepare(request)?;
    let tokens = prepared.estimated_tokens().unwrap_or(fallback);
    Ok((prepared, tokens))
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
                .filter_map(|p| {
                    if let PartBody::Text { text } = p.body {
                        Some(text)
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
enum ModelResponse {
    Stopped {
        content: Vec<Part>,
        reason: StopReason,
        stats: Usage,
    },
    Truncated {
        content: Vec<Part>,
        stats: Usage,
    },
    Cancelled {
        stats: Usage,
    },
    Failed {
        error: ProtocolError,
        stats: Usage,
    },
}
impl ModelResponse {
    const fn stats(&self) -> Usage {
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
    events: Option<&Events>,
    base_usage: Usage,
    cancellation: &CancellationToken,
) -> ModelResponse {
    let mut accumulator = ResponseAccumulator::new();
    let mut bytes = 0usize;
    loop {
        let next = tokio::select! {biased; ()=cancellation.cancelled()=>return accumulator.finish(ResponseEnd::Cancelled),next=stream.next()=>next};
        let Some(item) = next else {
            return accumulator.finish(ResponseEnd::Eof);
        };
        match item {
            Ok(ModelEvent::Stop(reason)) => {
                if let Some(events) = events {
                    events
                        .tail(
                            accumulator.content.clone(),
                            base_usage.saturating_add(accumulator.stats()),
                        )
                        .await;
                }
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
                accumulator.apply(events, item, base_usage).await;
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
    content: Vec<Part>,
    thought_started_at: Option<Instant>,
    first_output_at: Option<Instant>,
    last_published: Option<Instant>,
    input_tokens: u64,
    output_tokens: u64,
}
impl ResponseAccumulator {
    fn new() -> Self {
        Self {
            content: Vec::new(),
            thought_started_at: None,
            first_output_at: None,
            last_published: None,
            input_tokens: 0,
            output_tokens: 0,
        }
    }
    async fn apply(&mut self, events: Option<&Events>, event: ModelEvent, base_usage: Usage) {
        let usage_changed = matches!(event, ModelEvent::Usage { .. });
        match event {
            ModelEvent::Continuation(data) => {
                self.finish_thought();
                // A private-only block still has a durable Part identity, without visible text.
                let mut part = Part::new(PartBody::Reasoning {
                    text: String::new(),
                    elapsed_seconds: 0,
                });
                part.provider = Some(ProviderData {
                    route: events.map_or("", |e| e.route.as_str()).into(),
                    protocol: data.protocol,
                    model: data.model,
                    data: data.data,
                });
                self.content.push(part);
            }
            ModelEvent::Text(text) => {
                self.first_output_at.get_or_insert_with(Instant::now);
                self.finish_thought();
                match self.content.last_mut().map(|p| &mut p.body) {
                    Some(PartBody::Text { text: existing }) => existing.push_str(&text),
                    _ => self.content.push(Part::text(text)),
                }
            }
            ModelEvent::Reasoning(text) => {
                self.first_output_at.get_or_insert_with(Instant::now);
                match self.content.last_mut().map(|p| &mut p.body) {
                    Some(PartBody::Reasoning { text: existing, .. }) => existing.push_str(&text),
                    _ => {
                        self.thought_started_at = Some(Instant::now());
                        self.content.push(Part::new(PartBody::Reasoning {
                            text,
                            elapsed_seconds: 0,
                        }));
                    }
                }
            }
            ModelEvent::ToolCall {
                id,
                name,
                arguments,
            } => {
                self.first_output_at.get_or_insert_with(Instant::now);
                self.finish_thought();
                self.content.push(Part::new(PartBody::Tool {
                    call_id: id,
                    name,
                    progress: ToolProgress::Preparing {
                        input_text: arguments,
                    },
                }));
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
        if let Some(events) = events {
            if usage_changed
                || self
                    .last_published
                    .is_none_or(|at| at.elapsed() >= Duration::from_millis(50))
            {
                events
                    .tail(
                        self.content.clone(),
                        base_usage.saturating_add(self.stats()),
                    )
                    .await;
                self.last_published = Some(Instant::now());
            }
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
                self.content.retain(Part::is_confirmable);
                ModelResponse::Truncated {
                    content: self.content,
                    stats,
                }
            }
        }
    }
    fn stats(&self) -> Usage {
        Usage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            generation_ms: elapsed_generation_ms(self.first_output_at),
        }
    }
    fn finish_thought(&mut self) {
        let Some(started) = self.thought_started_at.take() else {
            return;
        };
        if let Some(PartBody::Reasoning {
            elapsed_seconds, ..
        }) = self.content.last_mut().map(|p| &mut p.body)
        {
            *elapsed_seconds = started.elapsed().as_secs();
        }
    }
}
fn has_tool_calls(content: &[Part]) -> bool {
    content
        .iter()
        .any(|p| matches!(p.body, PartBody::Tool { .. }))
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

fn should_retry(response: &ModelResponse) -> bool {
    match response {
        ModelResponse::Failed { error, .. } => retryable(error),
        ModelResponse::Truncated { .. } => true,
        ModelResponse::Stopped { .. } | ModelResponse::Cancelled { .. } => false,
    }
}

fn reject_duplicate_tool_calls(parts: &[Part]) -> Result<(), AshError> {
    let mut ids = HashSet::new();
    if parts
        .iter()
        .any(|part| matches!(&part.body, PartBody::Tool { call_id, .. } if !ids.insert(call_id)))
    {
        return Err(ProtocolError::InvalidResponse(
            "duplicate tool call id in one response".into(),
        )
        .into());
    }
    Ok(())
}

fn tool_calls_yielded(parts: &[Part]) -> bool {
    parts.iter().filter_map(Part::tool_call).any(|call| {
        call.result
            .as_ref()
            .is_ok_and(|output| output.control == ash_core::LoopControl::Yield)
    })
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
    use std::{
        collections::VecDeque,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Mutex,
        },
    };

    struct Scripted {
        responses: Mutex<VecDeque<Vec<ModelEvent>>>,
        requests: Mutex<Vec<ModelRequest>>,
        compact_after_output: bool,
    }
    impl ModelClient for Scripted {
        fn prepare(
            &self,
            request: ModelRequest,
        ) -> Result<PreparedModelRequest<'_>, ProtocolError> {
            let tokens = if self.compact_after_output
                && request.context.summary().is_none()
                && request
                    .context
                    .current()
                    .is_some_and(|(_, items)| !items.is_empty())
            {
                85
            } else {
                20
            };
            Ok(PreparedModelRequest::new(Some(tokens), move || {
                self.stream(request.clone())
            }))
        }
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            self.requests.lock().unwrap().push(request);
            let mut events = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected model call");
            events.push(ModelEvent::Stop(StopReason::EndTurn));
            Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
        }
    }
    async fn recorded_execution(
        model: Arc<dyn ModelClient>,
        context: Context,
        output: ToolOutput,
        effects: Arc<AtomicUsize>,
    ) -> (Outcome, Vec<Part>) {
        let session = SessionId::new();
        let branch = ash_core::BranchId::new();
        let id = MessageId::new();
        let mut input = Message::input(
            MessageId::new(),
            session,
            branch,
            Input::user("input"),
            ash_core::QueueOrder(1),
            "".into(),
        );
        let mut message = ash_core::Branch::root(branch, session)
            .claim(&mut input, id, "".into())
            .unwrap();
        let tool = ash_core::define_tool("effect", "effect", move |_, _: serde_json::Value| {
            let output = output.clone();
            effects.fetch_add(1, Ordering::SeqCst);
            async move { Ok::<_, ToolError>(output) }
        })
        .unwrap();
        let (sender, mut receiver) = mpsc::channel(64);
        let task = tokio::spawn(run(
            model,
            Agent::new(ash_core::ModelId::new("test"), vec![tool]).with_max_context_tokens(100),
            context,
            Execution {
                session_id: session,
                kind: MessageKind::Normal,
                committer: Committer::new(id, sender.clone()),
                events: Events::new(id, "test".into(), sender),
                cancellation: CancellationToken::new(),
                limits: Limits {
                    models: Arc::new(Semaphore::new(1)),
                    tools: Arc::new(Semaphore::new(1)),
                },
            },
        ));
        while let Some(event) = receiver.recv().await {
            if let EngineEvent::Commit(request) = event {
                message.confirm(request.parts, request.usage).unwrap();
                request.reply.send(Ok(Arc::new(message.clone()))).unwrap();
            }
        }
        (task.await.unwrap(), message.parts)
    }
    #[tokio::test]
    async fn streaming_tail_includes_cumulative_usage() {
        let (sender, mut receiver) = mpsc::channel(2);
        let events = Events::new(MessageId::new(), "test".into(), sender);
        let base = Usage {
            input_tokens: 5,
            output_tokens: 2,
            generation_ms: 10,
        };
        let mut accumulator = ResponseAccumulator::new();
        accumulator
            .apply(Some(&events), ModelEvent::Text("streaming".into()), base)
            .await;
        receiver.recv().await.unwrap();
        accumulator.last_published = Some(Instant::now());
        accumulator
            .apply(
                Some(&events),
                ModelEvent::Usage {
                    input_tokens: 12,
                    output_tokens: 7,
                },
                base,
            )
            .await;
        let EngineEvent::Tail { usage, .. } =
            tokio::time::timeout(Duration::from_secs(1), receiver.recv())
                .await
                .unwrap()
                .unwrap()
        else {
            panic!("expected a streaming tail");
        };
        assert_eq!(usage.input_tokens, 17);
        assert_eq!(usage.output_tokens, 9);
        assert!(usage.generation_ms >= base.generation_ms);
    }
    #[tokio::test]
    async fn retry_keeps_usage_without_committing_the_failed_attempts_content() {
        struct Retried(AtomicUsize);
        impl ModelClient for Retried {
            fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
                let first = self.0.fetch_add(1, Ordering::SeqCst) == 0;
                let (text, input_tokens, output_tokens) = if first {
                    ("discarded", 5, 2)
                } else {
                    ("confirmed", 12, 7)
                };
                Ok(Box::pin(futures::stream::iter([
                    Ok(ModelEvent::Text(text.into())),
                    Ok(ModelEvent::Usage {
                        input_tokens,
                        output_tokens,
                    }),
                    if first {
                        Err(ProtocolError::Request("retry this attempt".into()))
                    } else {
                        Ok(ModelEvent::Stop(StopReason::EndTurn))
                    },
                ])))
            }
        }
        let model = Arc::new(Retried(AtomicUsize::new(0)));
        let (outcome, parts) = recorded_execution(
            model.clone(),
            Context {
                model: ModelContext::default().with_current(Input::user("input"), Vec::new()),
                compaction: None,
            },
            "unused".into(),
            Arc::new(AtomicUsize::new(0)),
        )
        .await;
        assert_eq!(model.0.load(Ordering::SeqCst), 2);
        assert_eq!(outcome.result, MessageResult::Stopped(StopReason::EndTurn));
        assert_eq!(outcome.usage.input_tokens, 17);
        assert_eq!(outcome.usage.output_tokens, 9);
        assert_eq!(parts.len(), 1);
        assert!(matches!(&parts[0].body, PartBody::Text { text } if text == "confirmed"));
    }
    struct Budgeted {
        preparations: AtomicUsize,
        streams: AtomicUsize,
        tokens: usize,
        compaction_tokens: Option<usize>,
        retry: bool,
    }
    impl ModelClient for Budgeted {
        fn prepare(
            &self,
            request: ModelRequest,
        ) -> Result<PreparedModelRequest<'_>, ProtocolError> {
            self.preparations.fetch_add(1, Ordering::SeqCst);
            let tokens = if request.system.as_deref() == Some(COMPACTION_SYSTEM_PROMPT) {
                self.compaction_tokens.unwrap_or(self.tokens)
            } else {
                self.tokens
            };
            Ok(PreparedModelRequest::new(Some(tokens), move || {
                self.stream(request.clone())
            }))
        }
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            if self.streams.fetch_add(1, Ordering::SeqCst) == 0 && self.retry {
                return Err(ProtocolError::Request("temporary failure".into()));
            }
            Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text("done".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }
    #[tokio::test]
    async fn prepared_budget_controls_admission_and_retries_reuse_preparation() {
        for (tokens, accepted) in [(20, true), (101, false)] {
            let model = Arc::new(Budgeted {
                preparations: AtomicUsize::new(0),
                streams: AtomicUsize::new(0),
                tokens,
                compaction_tokens: None,
                retry: true,
            });
            let (outcome, _) = recorded_execution(
                model.clone(),
                Context {
                    // A protocol-specific estimate must override the generic estimate.
                    model: ModelContext::default()
                        .with_current(Input::user("x".repeat(1000)), Vec::new()),
                    compaction: None,
                },
                "unused".into(),
                Arc::new(AtomicUsize::new(0)),
            )
            .await;
            assert_eq!(model.preparations.load(Ordering::SeqCst), 1);
            if accepted {
                assert_eq!(outcome.result, MessageResult::Stopped(StopReason::EndTurn));
                assert_eq!(model.streams.load(Ordering::SeqCst), 2);
            } else {
                assert!(matches!(outcome.result, MessageResult::Failed(_)));
                assert_eq!(model.streams.load(Ordering::SeqCst), 0);
            }
        }
    }
    #[tokio::test]
    async fn compaction_rejects_prepared_wire_budget_before_starting_a_stream() {
        let model = Arc::new(Budgeted {
            preparations: AtomicUsize::new(0),
            streams: AtomicUsize::new(0),
            tokens: 85,
            compaction_tokens: Some(101),
            retry: false,
        });
        let mut prefix = ModelContext::default();
        prefix.push(Input::user("old"), Vec::new());
        let (outcome, _) = recorded_execution(
            model.clone(),
            Context {
                model: prefix
                    .clone()
                    .with_current(Input::user("current"), Vec::new()),
                compaction: Some(Compaction {
                    covered_through: MessageId::new(),
                    prefix,
                }),
            },
            "unused".into(),
            Arc::new(AtomicUsize::new(0)),
        )
        .await;
        assert_eq!(
            outcome.result,
            MessageResult::Failed(AppError::PayloadTooLarge.to_string())
        );
        assert_eq!(model.preparations.load(Ordering::SeqCst), 2);
        assert_eq!(model.streams.load(Ordering::SeqCst), 0);
    }
    fn tool_event() -> ModelEvent {
        ModelEvent::ToolCall {
            id: ash_core::ToolCallId::new(),
            name: "effect".into(),
            arguments: "{}".into(),
        }
    }
    #[tokio::test]
    async fn automatic_compaction_keeps_tool_results_confirmed_after_loading_context() {
        let mut prefix = ModelContext::default();
        prefix.push(
            Input::user("old"),
            vec![Arc::new(ash_core::Item::Text("answer".into()))],
        );
        let mut context = prefix.clone();
        context.push(
            Input::user("retained"),
            vec![Arc::new(ash_core::Item::Text("retained answer".into()))],
        );
        let context = context.with_current(Input::user("current"), Vec::new());
        let model = Arc::new(Scripted {
            responses: Mutex::new(VecDeque::from([
                vec![
                    ModelEvent::Reasoning("thought".into()),
                    ModelEvent::Text("working".into()),
                    tool_event(),
                    ModelEvent::Continuation(ash_core::Continuation {
                        protocol: "test".into(),
                        model: "test".into(),
                        data: serde_json::json!({"private":"old prefix"}),
                    }),
                ],
                vec![ModelEvent::Text("summary".into())],
                vec![ModelEvent::Text("done".into())],
            ])),
            requests: Mutex::new(Vec::new()),
            compact_after_output: true,
        });
        let effects = Arc::new(AtomicUsize::new(0));
        let (outcome, parts) = recorded_execution(
            model.clone(),
            Context {
                model: context,
                compaction: Some(Compaction {
                    covered_through: MessageId::new(),
                    prefix,
                }),
            },
            "tool result".into(),
            effects.clone(),
        )
        .await;
        assert_eq!(outcome.result, MessageResult::Stopped(StopReason::EndTurn));
        assert_eq!(effects.load(Ordering::SeqCst), 1);
        assert!(parts
            .iter()
            .any(|part| matches!(part.body, PartBody::Summary { .. })));
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        let resumed = &requests[2].context;
        assert_eq!(resumed.summary(), Some("summary"));
        assert_eq!(resumed.history().len(), 1);
        assert_eq!(resumed.history()[0].0.text(), "retained");
        let (input, items) = resumed.current().unwrap();
        assert_eq!(input.text(), "current");
        assert!(items.iter().any(|item| matches!(item.as_ref(), ash_core::Item::Thought { text, .. } if text == "thought")));
        assert!(items
            .iter()
            .any(|item| matches!(item.as_ref(), ash_core::Item::Text(text) if text == "working")));
        assert_eq!(
            items
                .iter()
                .filter_map(|item| item.tool_call())
                .next()
                .unwrap()
                .result
                .as_ref()
                .unwrap()
                .text,
            "tool result"
        );
        assert!(!items
            .iter()
            .any(|item| matches!(item.as_ref(), ash_core::Item::Continuation(_))));
    }
    #[tokio::test]
    async fn tool_images_use_content_bytes_and_reject_oversized_results_before_confirmation() {
        for (bytes, nested, accepted) in [
            (3 * 1024 * 1024, false, true),
            (3 * 1024 * 1024, true, true),
            (8 * 1024 * 1024, false, false),
            (8 * 1024 * 1024, true, false),
        ] {
            let model = Arc::new(Scripted {
                responses: Mutex::new(VecDeque::from([
                    vec![tool_event()],
                    vec![ModelEvent::Text("done".into())],
                ])),
                requests: Mutex::new(Vec::new()),
                compact_after_output: false,
            });
            let mut output = ToolOutput::with_attachments(
                "image",
                vec![ash_core::Content::Image {
                    media_type: "image/png".into(),
                    data: vec![255; bytes].into(),
                }],
            );
            if nested {
                output.messages.push(ash_core::ReceivedInput {
                    message_id: MessageId::new(),
                    session_id: SessionId::new(),
                    input: Input {
                        content: std::mem::take(&mut output.attachments),
                    },
                });
            }
            let (outcome, parts) = recorded_execution(
                model.clone(),
                Context {
                    model: ModelContext::default().with_current(Input::user("input"), Vec::new()),
                    compaction: None,
                },
                output.clone(),
                Arc::new(AtomicUsize::new(0)),
            )
            .await;
            if accepted {
                assert_eq!(outcome.result, MessageResult::Stopped(StopReason::EndTurn));
                let requests = model.requests.lock().unwrap();
                let call = requests[1]
                    .context
                    .current()
                    .unwrap()
                    .1
                    .iter()
                    .find_map(|item| item.tool_call())
                    .unwrap();
                assert_eq!(call.result.as_ref().unwrap(), &output);
                assert!(parts.iter().any(|part| part.tool_call().is_some()));
            } else {
                assert!(matches!(outcome.result, MessageResult::Failed(_)));
                assert!(parts.is_empty());
                assert_eq!(model.requests.lock().unwrap().len(), 1);
            }
        }
    }
    struct Fake {
        calls: Arc<AtomicUsize>,
        duplicate: bool,
    }
    impl ModelClient for Fake {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut events = vec![Ok(ModelEvent::ToolCall {
                id: ash_core::ToolCallId::from_provider("same"),
                name: "effect".into(),
                arguments: "{}".into(),
            })];
            if self.duplicate {
                events.push(Ok(ModelEvent::ToolCall {
                    id: ash_core::ToolCallId::from_provider("same"),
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
        let id = MessageId::new();
        let committer = Committer::new(id, sender.clone());
        let events = Events::new(id, "test".into(), sender);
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
                kind: MessageKind::Normal,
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
        assert!(matches!(outcome.result, MessageResult::Failed(_)));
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
        assert!(matches!(outcome.result, MessageResult::Failed(_)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
