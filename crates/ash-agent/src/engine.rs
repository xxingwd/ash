use crate::{
    context::{context_bytes, estimate_request_tokens, estimate_tokens, needs_compaction},
    Agent,
};
use ash_core::{
    AppError, AshError, CancellationToken, Input, Message, MessageId, MessageKind, MessageResult,
    ModelClient, ModelContext, ModelEvent, ModelRequest, ModelStream, Part, PartBody, PartId,
    ProtocolError, ProviderData, SessionId, StopReason, ToolContext, ToolError, ToolOutput,
    ToolProgress, ToolTimeout, Usage,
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

pub enum EngineEvent {
    Commit(CommitRequest),
    Tail {
        message_id: MessageId,
        parts: Vec<Part>,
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
    async fn tail(&self, parts: Vec<Part>) {
        let _ = self
            .sender
            .send(EngineEvent::Tail {
                message_id: self.message_id,
                parts,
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
        loop {
            if self.cancellation.is_cancelled() {
                return Err(AshError::Cancelled);
            }
            let mut request = self.request();
            let mut tokens = request_tokens(self.model.as_ref(), request.view());
            if needs_compaction(tokens, self.agent.max_context_tokens())
                && self.context.compaction.is_some()
            {
                self.compact().await?;
                request = self.request();
                tokens = request_tokens(self.model.as_ref(), request.view());
            }
            if tokens > self.agent.max_context_tokens() {
                return Err(AshError::Config(format!(
                    "context {tokens} exceeds model limit {}",
                    self.agent.max_context_tokens()
                )));
            }
            match self.call(request, true).await? {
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
        request: ModelRequest,
        stream_tail: bool,
    ) -> Result<ModelResponse, AshError> {
        let prepared = self.model.prepare(request)?;
        for attempt in 0..=MAX_RETRIES {
            if stream_tail {
                self.events.tail(Vec::new()).await;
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
            let retry = matches!(&response,ModelResponse::Failed{error,..} if retryable(error))
                || matches!(response, ModelResponse::Truncated { .. });
            if !retry || attempt == MAX_RETRIES {
                return Ok(response);
            }
            if stream_tail {
                self.events.tail(Vec::new()).await;
            }
            tokio::select! {
                _ = self.cancellation.cancelled() => return Err(AshError::Cancelled),
                _ = tokio::time::sleep(retry_delay(attempt)) => {},
            }
        }
        Err(AshError::Config("model retry exhausted".into()))
    }
    async fn output(&mut self, mut parts: Vec<Part>, execute: bool) -> Result<bool, AshError> {
        let mut ids = HashSet::new();
        if parts
            .iter()
            .any(|p| matches!(&p.body, PartBody::Tool { call_id,.. } if !ids.insert(call_id)))
        {
            return Err(ProtocolError::InvalidResponse(
                "duplicate tool call id in one response".into(),
            )
            .into());
        }
        if execute {
            // Each batch still runs tools in parallel; results keep the original Part order.
            for batch in parts.chunks_mut(8) {
                let completed = join_all(
                    batch
                        .iter()
                        .filter(|p| matches!(p.body, PartBody::Tool { .. }))
                        .map(|p| self.tool(p)),
                )
                .await;
                for part in completed {
                    if let Some(target) = batch.iter_mut().find(|p| p.id == part.id) {
                        *target = part;
                    }
                }
            }
        } else {
            parts.retain(Part::is_confirmable);
        }
        let yielded = parts.iter().filter_map(Part::tool_call).any(|c| {
            c.result
                .as_ref()
                .is_ok_and(|v| v.control == ash_core::LoopControl::Yield)
        });
        if !parts.is_empty() {
            if serde_json::to_vec(&parts)
                .map_err(|e| AshError::Storage(e.to_string()))?
                .len()
                > MAX_OUTPUT_BYTES
            {
                return Err(AppError::PayloadTooLarge.into());
            }
            let items = parts
                .iter()
                .flat_map(|p| {
                    let (protocol, model) = p
                        .provider
                        .as_ref()
                        .map(|d| (d.protocol.as_str(), d.model.as_str()))
                        .unwrap_or(("", ""));
                    p.model_items(&self.events.route, protocol, model)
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
        }
        Ok(yielded)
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
            ToolTimeout::Session => Some(self.agent.tool_timeout()),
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
        let response = self
            .call(
                ModelRequest {
                    model: self.agent.model().clone(),
                    session_id: Some(self.session_id),
                    system: Some(COMPACTION_SYSTEM_PROMPT.into()),
                    context: ModelContext::default().with_current(Input::user(prompt), Vec::new()),
                    tools: Vec::new(),
                    max_tokens: None,
                },
                false,
            )
            .await?;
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
                    events.tail(accumulator.content.clone()).await;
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
    async fn apply(&mut self, events: Option<&Events>, event: ModelEvent) {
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
            if self
                .last_published
                .is_none_or(|at| at.elapsed() >= Duration::from_millis(50))
            {
                events.tail(self.content.clone()).await;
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
