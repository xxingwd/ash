use crate::{
    capabilities::Capabilities,
    context::{context_bytes, estimate_request_tokens, needs_compaction},
    Agent,
};
use ash_core::{
    AppError, AshError, CancellationToken, Input, Message, MessageId, MessageKind, MessageResult,
    ModelClient, ModelContext, ModelEvent, ModelRequest, ModelStream, Part, PartBody, PartId,
    PreparedModelRequest, ProtocolError, ProviderData, SessionId, StopReason, SummaryProgress,
    ToolContext, ToolError, ToolOutput, ToolProgress, ToolTimeout, Usage,
};
use futures::{stream, StreamExt};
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
    tools_hash: Option<String>,
    sender: mpsc::Sender<EngineEvent>,
}
impl Events {
    pub fn new(message_id: MessageId, route: String, sender: mpsc::Sender<EngineEvent>) -> Self {
        Self {
            message_id,
            route,
            tools_hash: None,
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
    let state = State {
        capabilities: Capabilities::new(&agent),
        context: context.model,
        compaction: context.compaction.map(Arc::new),
        revisions: Default::default(),
    };
    let mut runner = Runner {
        model: model.as_ref(),
        agent,
        state,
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
        async {
            runner.prepare(ash_core::PrepareBoundary::Start).await?;
            runner.run_loop().await
        }
        .await
    };
    let result = match result {
        Ok(result) => result,
        Err(AshError::Cancelled) => MessageResult::Cancelled,
        Err(error) => MessageResult::Failed(error.to_string()),
    };
    runner.committer.finish(result, runner.usage)
}
struct Runner<'a> {
    model: &'a dyn ModelClient,
    agent: Agent,
    state: State,
    session_id: SessionId,
    committer: Committer,
    events: Events,
    cancellation: CancellationToken,
    limits: Limits,
    usage: Usage,
}

#[derive(Clone)]
struct State {
    capabilities: Capabilities,
    context: ModelContext,
    compaction: Option<Arc<Compaction>>,
    revisions: std::collections::BTreeMap<ash_core::ExtensionKind, u64>,
}

/// Parts and the exact candidate state derived from them travel together to confirmation.
struct ValidatedTransition {
    parts: Vec<Part>,
    next: State,
}

impl State {
    fn transition(
        mut self,
        agent: &Agent,
        route: &str,
        parts: Vec<Part>,
    ) -> Result<ValidatedTransition, AshError> {
        if parts
            .iter()
            .map(Part::byte_len)
            .fold(0usize, usize::saturating_add)
            > MAX_OUTPUT_BYTES
        {
            return Err(AppError::PayloadTooLarge.into());
        }
        for part in &parts {
            if let PartBody::ContextBaseline { values } = &part.body {
                self.context.reset_baseline(values.clone());
            }
        }
        let items = parts
            .iter()
            .flat_map(|part| {
                let (protocol, model) = part
                    .provider
                    .as_ref()
                    .map(|data| (data.protocol.as_str(), data.model.as_str()))
                    .unwrap_or(("", ""));
                part.model_items(route, protocol, model)
            })
            .collect::<Vec<_>>();
        self.capabilities.apply_items(agent, &items)?;
        if !items.is_empty() {
            self.context
                .append_current(items.into_iter().map(Arc::new))?;
        }
        let hash = tools_hash(&self.capabilities.definitions())?;
        self.context.retain_continuations(&hash);
        self.validate()?;
        Ok(ValidatedTransition { parts, next: self })
    }

    fn validate(&self) -> Result<(), AshError> {
        crate::extension::validate_catalogs(&self.context.effective_context())?;
        if context_bytes(&self.context) > MAX_OUTPUT_BYTES {
            return Err(AppError::PayloadTooLarge.into());
        }
        Ok(())
    }
}

impl<'a> Runner<'a> {
    async fn preparation(
        &self,
        boundary: ash_core::PrepareBoundary,
    ) -> Result<(State, Vec<ash_core::ContextUpdate>), AshError> {
        let confirmed = self.state.context.effective_context();
        let working_directory = self.agent.working_directory();
        let context = ash_core::PrepareContext {
            session_id: self.session_id,
            message_id: self.committer.message_id,
            working_directory: &working_directory,
            cancellation: &self.cancellation,
            boundary,
        };
        let prepared =
            crate::extension::observe(&self.agent.extensions, &self.state.revisions, &context)
                .await?;
        let effective = confirmed.updated(&prepared.updates);
        crate::extension::validate_catalogs(&effective)?;
        let mut next = self.state.clone();
        next.capabilities
            .refresh(&self.agent, prepared.tools, &effective)?;
        next.revisions.extend(prepared.revisions);
        Ok((next, confirmed.pending(&prepared.updates)))
    }
    async fn prepare(&mut self, boundary: ash_core::PrepareBoundary) -> Result<(), AshError> {
        if self.agent.extensions.is_empty() && !matches!(boundary, ash_core::PrepareBoundary::Start)
        {
            return Ok(());
        }
        let (next, updates) = self.preparation(boundary).await?;
        if self.cancellation.is_cancelled() {
            return Err(AshError::Cancelled);
        }
        let parts = if self.state.context.baseline().is_none() {
            vec![Part::new(PartBody::ContextBaseline {
                values: self
                    .state
                    .context
                    .effective_context()
                    .updated(&updates)
                    .into_updates(),
            })]
        } else {
            updates
                .into_iter()
                .map(|update| Part::new(PartBody::Context { update }))
                .collect()
        };
        let transition = next.transition(&self.agent, &self.events.route, parts)?;
        self.confirm(transition).await
    }
    fn request(&self, context: ModelContext) -> ModelRequest {
        ModelRequest {
            model: self.agent.model().clone(),
            session_id: Some(self.session_id),
            system: self
                .agent
                .prompt_with_tools(self.state.capabilities.tools()),
            context,
            tools: self.state.capabilities.definitions(),
            max_tokens: None,
        }
    }
    async fn run_loop(&mut self) -> Result<MessageResult, AshError> {
        loop {
            if self.cancellation.is_cancelled() {
                return Err(AshError::Cancelled);
            }
            self.prepare(ash_core::PrepareBoundary::ModelRequest)
                .await?;
            let (prepared, tokens) =
                prepare_request(self.model, self.request(self.state.context.clone()))?;
            let prepared = if needs_compaction(tokens, self.agent.max_context_tokens())
                && self.state.compaction.is_some()
            {
                drop(prepared);
                self.compact().await?
            } else {
                if tokens > self.agent.max_context_tokens() {
                    return Err(AshError::Config(format!(
                        "context {tokens} exceeds model limit {}",
                        self.agent.max_context_tokens()
                    )));
                }
                prepared
            };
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
        let events = Events {
            tools_hash: Some(tools_hash(&self.state.capabilities.definitions())?),
            ..self.events.clone()
        };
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
                        stream_tail.then_some(&events),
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
        let mut next = self.state.clone();
        if execute {
            if !self.agent.extensions.is_empty() {
                let (prepared, updates) = self
                    .preparation(ash_core::PrepareBoundary::ToolBatch)
                    .await?;
                next = prepared;
                if !updates.is_empty() {
                    for part in &mut parts {
                        if let PartBody::Tool { progress, .. } = &mut part.body {
                            let input = match progress {
                                ToolProgress::Preparing { input_text } => {
                                    serde_json::from_str(input_text).unwrap_or_default()
                                }
                                ToolProgress::Running { input }
                                | ToolProgress::Finished { input, .. } => input.clone(),
                            };
                            *progress = ToolProgress::Finished { input, result: Err("Not executed: instructions changed. Read the following context update and decide again for the entire tool batch.".into()) };
                            part.provider = None;
                        }
                    }
                    parts.extend(
                        updates
                            .into_iter()
                            .map(|update| Part::new(PartBody::Context { update })),
                    );
                    next.context.invalidate_continuations();
                    let transition = next.transition(&self.agent, &self.events.route, parts)?;
                    self.confirm(transition).await?;
                    return Ok(false);
                }
            }
            self.execute_tool_batches(&next.capabilities, &mut parts)
                .await;
        } else {
            parts.retain(Part::is_confirmable);
        }
        let yielded = tool_calls_yielded(&parts);
        let transition = next.transition(&self.agent, &self.events.route, parts)?;
        self.confirm(transition).await?;
        Ok(yielded)
    }
    async fn execute_tool_batches(&self, capabilities: &Capabilities, parts: &mut [Part]) {
        for batch in parts.chunks_mut(8) {
            stream::iter(batch)
                .for_each_concurrent(None, |part| self.tool(capabilities, part))
                .await;
        }
    }
    async fn confirm(&mut self, transition: ValidatedTransition) -> Result<(), AshError> {
        let ValidatedTransition { parts, next } = transition;
        if !parts.is_empty() {
            self.committer.commit(parts, self.usage).await?;
        }
        self.state = next;
        Ok(())
    }
    async fn tool(&self, capabilities: &Capabilities, part: &mut Part) {
        let PartBody::Tool { name, progress, .. } = &mut part.body else {
            return;
        };
        let ToolProgress::Preparing { input_text } = progress else {
            return;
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
            Ok(arguments) => {
                self.execute_tool(capabilities, part.id, &name, arguments)
                    .await
            }
            Err(error) => Err(error),
        };
        let result = limit_tool_result(result).map_err(|e| e.to_string());
        let PartBody::Tool { progress, .. } = &mut part.body else {
            return;
        };
        *progress = ToolProgress::Finished { input, result };
        self.events.tool(part.clone()).await;
    }
    async fn execute_tool(
        &self,
        capabilities: &Capabilities,
        part_id: PartId,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let tool = capabilities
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
                capabilities.validate_output(&self.agent, &output)?;
                Ok(output)
            })
            .await?
    }
    async fn compact(&mut self) -> Result<PreparedModelRequest<'a>, AshError> {
        let plan = self
            .state
            .compaction
            .clone()
            .ok_or_else(|| AshError::Config("no complete history prefix to compact".into()))?;
        let started = Instant::now();
        let mut part = Part::new(PartBody::Summary {
            progress: SummaryProgress::Running {
                started_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            },
        });
        self.events.tail(vec![part.clone()], self.usage).await;
        let result = self.compact_text(&plan.prefix).await.and_then(|summary| {
            self.compacted_state(&plan, &summary)
                .map(|(next, prepared)| (summary, next, prepared))
        });
        let elapsed_seconds = started.elapsed().as_secs();
        let progress = match &result {
            Ok((text, _, _)) => SummaryProgress::Finished {
                text: text.clone(),
                covered_through: plan.covered_through,
                elapsed_seconds,
            },
            Err(AshError::Cancelled) => SummaryProgress::Cancelled { elapsed_seconds },
            Err(error) => SummaryProgress::Failed {
                elapsed_seconds,
                error: error.to_string(),
            },
        };
        part.body = PartBody::Summary { progress };
        let mut parts = vec![part];
        let (next, prepared) = match result {
            Ok((_, next, prepared)) => {
                parts.push(Part::new(PartBody::ContextBaseline {
                    values: next.context.effective_context().into_updates(),
                }));
                (next, Ok(prepared))
            }
            Err(error) => (self.state.clone(), Err(error)),
        };
        let transition = next.transition(&self.agent, &self.events.route, parts)?;
        self.confirm(transition).await?;
        prepared
    }

    fn compacted_state(
        &self,
        plan: &Compaction,
        summary: &str,
    ) -> Result<(State, PreparedModelRequest<'a>), AshError> {
        let mut next = self.state.clone();
        next.context
            .compact(plan.prefix.history().len(), summary.to_owned())?;
        next.compaction = None;
        next.validate()?;
        let (prepared, tokens) = prepare_request(self.model, self.request(next.context.clone()))?;
        if tokens > self.agent.max_context_tokens() {
            return Err(AshError::Config(format!(
                "context {tokens} exceeds model limit {} after compaction",
                self.agent.max_context_tokens()
            )));
        }
        Ok((next, prepared))
    }
    async fn compact_text(&mut self, prefix: &ModelContext) -> Result<String, AshError> {
        let prompt = prefix
            .compact_prompt()
            .map_err(|e| AshError::Config(e.to_string()))?
            .ok_or_else(|| AshError::Config("no history to compact".into()))?;
        let (prepared, tokens) = prepare_request(
            self.model,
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
        summary_text(self.call(prepared, false).await?)
    }
}
fn tools_hash(tools: &[ash_core::ToolDefinition]) -> Result<String, AshError> {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(tools).map_err(|error| AshError::Config(error.to_string()))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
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
                accumulator.update(events, item, base_usage).await;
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
    fn apply(&mut self, event: ModelEvent, route: &str) {
        match event {
            ModelEvent::Continuation(data) => {
                self.finish_thought();
                // A private-only block still has a durable Part identity, without visible text.
                let mut part = Part::new(PartBody::Reasoning {
                    text: String::new(),
                    elapsed_seconds: 0,
                });
                part.provider = Some(ProviderData {
                    tools_hash: data.tools_hash,
                    route: route.into(),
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
                    Some(PartBody::Reasoning { text: existing, .. })
                        if self.thought_started_at.is_some() =>
                    {
                        existing.push_str(&text);
                    }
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
    }
    async fn update(&mut self, events: Option<&Events>, mut event: ModelEvent, base_usage: Usage) {
        let usage_changed = matches!(event, ModelEvent::Usage { .. });
        let part_count = self.content.len();
        if let ModelEvent::Continuation(data) = &mut event {
            data.tools_hash = events.and_then(|events| events.tools_hash.clone());
        }
        self.apply(event, events.map_or("", |events| events.route.as_str()));
        if let Some(events) = events {
            if self.content.len() != part_count
                || usage_changed
                || self
                    .last_published
                    .is_none_or(|at| at.elapsed() >= Duration::from_millis(50))
            {
                self.stamp_thought();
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
    fn stamp_thought(&mut self) {
        let Some(started) = self.thought_started_at else {
            return;
        };
        if let Some(PartBody::Reasoning {
            elapsed_seconds, ..
        }) = self.content.last_mut().map(|part| &mut part.body)
        {
            *elapsed_seconds = started.elapsed().as_secs();
        }
    }
    fn finish_thought(&mut self) {
        self.stamp_thought();
        self.thought_started_at = None;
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

    #[tokio::test]
    async fn publishes_thought_elapsed_before_completion() {
        let (sender, mut receiver) = mpsc::channel(4);
        let events = Events::new(MessageId::new(), "test/model".into(), sender);
        let mut response = ResponseAccumulator::new();
        response
            .update(
                Some(&events),
                ModelEvent::Reasoning("first".into()),
                Usage::default(),
            )
            .await;
        receiver.recv().await.unwrap();
        response.thought_started_at = Some(Instant::now() - Duration::from_secs(2));
        response.last_published = None;
        response
            .update(
                Some(&events),
                ModelEvent::Reasoning(" second".into()),
                Usage::default(),
            )
            .await;
        let EngineEvent::Tail { parts, .. } = receiver.recv().await.unwrap() else {
            panic!("expected streamed parts");
        };
        assert!(
            matches!(&parts[0].body, PartBody::Reasoning { text, elapsed_seconds }
            if text == "first second" && *elapsed_seconds >= 2)
        );
        assert!(response.thought_started_at.is_some());
    }

    #[test]
    fn freezes_thought_elapsed_when_text_starts() {
        let mut response = ResponseAccumulator::new();
        response.apply(ModelEvent::Reasoning("thought".into()), "");
        response.thought_started_at = Some(Instant::now() - Duration::from_secs(3));
        response.apply(ModelEvent::Text("answer".into()), "");
        let thought = response.content[0].clone();
        response.stamp_thought();
        assert_eq!(response.content[0], thought);
        assert!(response.thought_started_at.is_none());
        assert!(
            matches!(thought.body, PartBody::Reasoning { elapsed_seconds, .. } if elapsed_seconds >= 3)
        );
    }

    #[test]
    fn starts_thought_timer_after_private_continuation() {
        let mut response = ResponseAccumulator::new();
        response.apply(
            ModelEvent::Continuation(ash_core::Continuation {
                tools_hash: None,
                protocol: "test".into(),
                model: "model".into(),
                data: serde_json::json!({"private": "opaque"}),
            }),
            "",
        );
        response.apply(ModelEvent::Reasoning("visible".into()), "");
        assert_eq!(response.content.len(), 2);
        assert!(response.content[0].provider.is_some());
        assert!(response.content[1].provider.is_none());
        assert!(response.thought_started_at.is_some());
    }

    #[test]
    fn applies_model_events_without_publication() {
        let mut response = ResponseAccumulator::new();
        let call_id = ash_core::ToolCallId::new();
        for event in [
            ModelEvent::Reasoning("first".into()),
            ModelEvent::Reasoning(" thought".into()),
            ModelEvent::Text("an".into()),
            ModelEvent::Text(" answer".into()),
            ModelEvent::ToolCall {
                id: call_id.clone(),
                name: "effect".into(),
                arguments: "{\"value\":1}".into(),
            },
            ModelEvent::Continuation(ash_core::Continuation {
                protocol: "test".into(),
                model: "model".into(),
                data: serde_json::json!({"private": "opaque"}),
                tools_hash: None,
            }),
            ModelEvent::Usage {
                input_tokens: 12,
                output_tokens: 7,
            },
            ModelEvent::Usage {
                input_tokens: 5,
                output_tokens: 9,
            },
            ModelEvent::Stop(StopReason::EndTurn),
        ] {
            response.apply(event, "test/model");
        }
        assert_eq!(response.content.len(), 4);
        assert!(matches!(&response.content[0].body,
            PartBody::Reasoning { text, .. } if text == "first thought"));
        assert!(matches!(&response.content[1].body,
            PartBody::Text { text } if text == "an answer"));
        assert!(matches!(&response.content[2].body,
            PartBody::Tool { call_id: id, name, progress: ToolProgress::Preparing { input_text } }
            if id == &call_id && name == "effect" && input_text == "{\"value\":1}"));
        assert_eq!(
            response.content[3].provider,
            Some(ProviderData {
                route: "test/model".into(),
                protocol: "test".into(),
                model: "model".into(),
                data: serde_json::json!({"private": "opaque"}),
                tools_hash: None,
            })
        );
        assert_eq!(response.stats().input_tokens, 12);
        assert_eq!(response.stats().output_tokens, 9);
        assert!(response.last_published.is_none());
        assert!(response.thought_started_at.is_none());
    }

    #[derive(Default)]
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
    fn confirmation_runner(
        model: &dyn ModelClient,
        agent: Agent,
        context: ModelContext,
    ) -> (Runner<'_>, mpsc::Receiver<EngineEvent>) {
        let (sender, receiver) = mpsc::channel(8);
        let id = MessageId::new();
        let state = State {
            capabilities: Capabilities::new(&agent),
            context,
            compaction: None,
            revisions: Default::default(),
        };
        (
            Runner {
                model,
                agent,
                state,
                session_id: SessionId::new(),
                committer: Committer::new(id, sender.clone()),
                events: Events::new(id, "test".into(), sender),
                cancellation: CancellationToken::new(),
                limits: Limits {
                    models: Arc::new(Semaphore::new(1)),
                    tools: Arc::new(Semaphore::new(1)),
                },
                usage: Usage::default(),
            },
            receiver,
        )
    }

    fn skill_result(tools: Vec<String>) -> Part {
        Part::new(PartBody::Tool {
            call_id: ash_core::ToolCallId::new(),
            // Effects have meaning independently of a tool's name or argument shape.
            name: "custom_loader".into(),
            progress: ToolProgress::Finished {
                input: serde_json::json!({"unrelated": true}),
                result: Ok(ToolOutput {
                    effects: vec![ash_core::ToolEffect::SkillLoaded {
                        name: "review".into(),
                        tools,
                    }],
                    ..ToolOutput::from("loaded")
                }),
            },
        })
    }

    fn restricted_agent() -> Agent {
        Agent::new(
            ash_core::ModelId::new("test"),
            vec![
                ash_core::define_tool("edit", "edit", |_, (): ()| async { Ok("edited") }).unwrap(),
            ],
        )
        .configure(&crate::AgentConfig::new(
            ash_core::ModelId::new("test"),
            Some(
                crate::Profile::parse("empty", "---\ndescription: empty\ntools: ''\n---\nnone")
                    .unwrap(),
            ),
            None,
        ))
        .unwrap()
    }

    #[tokio::test]
    async fn rejected_commit_preserves_context_capabilities_and_source_revisions() {
        let agent = restricted_agent();
        let model = Scripted::default();
        let (mut runner, mut receiver) = confirmation_runner(
            &model,
            agent,
            ModelContext::default().with_current(Input::user("input"), vec![]),
        );
        let original = runner.state.context.clone();
        let mut next = runner.state.clone();
        next.revisions.insert(ash_core::ExtensionKind::Skills, 7);
        let reject = async {
            let EngineEvent::Commit(request) = receiver.recv().await.unwrap() else {
                panic!("expected commit")
            };
            request
                .reply
                .send(Err(AppError::StorageUnavailable.into()))
                .unwrap();
        };
        let transition = next
            .transition(
                &runner.agent,
                &runner.events.route,
                vec![skill_result(vec!["edit".into()])],
            )
            .unwrap();
        let (result, ()) = tokio::join!(runner.confirm(transition), reject);
        assert!(result.is_err());
        assert_eq!(runner.state.context, original);
        assert!(runner.state.capabilities.tools().next().is_none());
        assert!(runner.state.revisions.is_empty());
    }

    #[tokio::test]
    async fn invalid_candidates_never_reach_the_committer() {
        let cases = [
            (
                ModelContext::default(),
                Part::new(PartBody::Text {
                    text: "missing current input".into(),
                }),
            ),
            (
                ModelContext::default()
                    .with_current(Input::user("x".repeat(MAX_OUTPUT_BYTES / 2)), vec![]),
                Part::new(PartBody::Text {
                    text: "y".repeat(MAX_OUTPUT_BYTES / 2 + 1),
                }),
            ),
            (
                ModelContext::default().with_current(Input::user("input"), vec![]),
                skill_result(vec!["missing".into()]),
            ),
        ];
        for (context, part) in cases {
            let model = Scripted::default();
            let (runner, mut receiver) =
                confirmation_runner(&model, restricted_agent(), context.clone());
            let next = runner.state.clone();
            let result = next.transition(&runner.agent, &runner.events.route, vec![part]);
            assert!(result.is_err());
            assert!(matches!(
                receiver.try_recv(),
                Err(mpsc::error::TryRecvError::Empty)
            ));
            assert_eq!(runner.state.context, context);
            assert!(runner.state.capabilities.tools().next().is_none());
        }
    }

    #[tokio::test]
    async fn confirmed_typed_effects_enable_tools_without_inspecting_tool_names_or_arguments() {
        let agent = restricted_agent();
        let model = Scripted::default();
        let (mut runner, mut receiver) = confirmation_runner(
            &model,
            agent.clone(),
            ModelContext::default().with_current(Input::user("input"), vec![]),
        );
        let next = runner.state.clone();
        let accept = async {
            let EngineEvent::Commit(request) = receiver.recv().await.unwrap() else {
                panic!("expected commit")
            };
            let message = Message::input(
                MessageId::new(),
                SessionId::new(),
                ash_core::BranchId::new(),
                "ack".into(),
                ash_core::QueueOrder(1),
                String::new(),
            );
            request.reply.send(Ok(Arc::new(message))).unwrap();
        };
        let transition = next
            .transition(
                &runner.agent,
                &runner.events.route,
                vec![skill_result(vec!["edit".into()])],
            )
            .unwrap();
        let (result, ()) = tokio::join!(runner.confirm(transition), accept);
        result.unwrap();
        assert_eq!(
            runner.state.capabilities.tools().next().unwrap().name(),
            "edit"
        );
        let catalog = [ash_core::ContextUpdate::SkillCatalog {
            entries: vec![ash_core::SkillEntry {
                name: "review".into(),
                description: "review".into(),
                tools: vec!["edit".into()],
            }],
        }];
        let catalog = ash_core::EffectiveContext::from_iter(&catalog);
        runner
            .state
            .capabilities
            .refresh(&agent, vec![], &catalog)
            .unwrap();
        assert_eq!(
            runner.state.capabilities.tools().next().unwrap().name(),
            "edit"
        );
        let mut another_execution = Capabilities::new(&agent);
        another_execution.refresh(&agent, vec![], &catalog).unwrap();
        assert!(another_execution.tools().next().is_none());
        assert!(agent.tools().next().is_none());
    }

    #[test]
    fn catalog_budget_validates_effective_values_instead_of_accumulating_history() {
        let agent = Agent::new(ash_core::ModelId::new("test"), vec![]);
        let catalogs = ["old", "new"].map(|name| {
            Arc::new(ash_core::Item::Context(
                ash_core::ContextUpdate::SkillCatalog {
                    entries: vec![ash_core::SkillEntry {
                        name: name.into(),
                        description: "x".repeat(40 * 1024),
                        tools: vec![],
                    }],
                },
            ))
        });
        let state = State {
            capabilities: Capabilities::new(&agent),
            context: ModelContext::default().with_current(Input::user("input"), catalogs.to_vec()),
            compaction: None,
            revisions: Default::default(),
        };
        state.validate().unwrap();
        assert_eq!(state.context.current().unwrap().1.len(), 2);
    }

    fn compaction_runner(model: &dyn ModelClient) -> (Runner<'_>, mpsc::Receiver<EngineEvent>) {
        let agent = Agent::new(ash_core::ModelId::new("test"), vec![]);
        let mut prefix = ModelContext::default().with_baseline(vec![]);
        prefix.push(Input::user("history"), vec![]);
        let (mut runner, receiver) = confirmation_runner(
            model,
            agent,
            prefix.clone().with_current(Input::user("current"), vec![]),
        );
        runner.state.compaction = Some(Arc::new(Compaction {
            covered_through: MessageId::new(),
            prefix,
        }));
        (runner, receiver)
    }

    fn instruction_update(body: &str) -> ash_core::ContextUpdate {
        ash_core::ContextUpdate::Instructions {
            files: vec![ash_core::InstructionFile {
                path: "AGENTS.md".into(),
                body: body.into(),
            }],
        }
    }

    #[tokio::test]
    async fn chronological_update_preserves_confirmed_baseline() {
        let model = Scripted::default();
        let initial = instruction_update("initial");
        let update = instruction_update("later");
        let context = ModelContext::default()
            .with_baseline(vec![initial.clone()])
            .with_current(Input::user("input"), vec![]);
        let (mut runner, mut receiver) = confirmation_runner(
            &model,
            Agent::new(ash_core::ModelId::new("test"), vec![]),
            context,
        );
        let transition = runner
            .state
            .clone()
            .transition(
                &runner.agent,
                &runner.events.route,
                vec![Part::new(PartBody::Context {
                    update: update.clone(),
                })],
            )
            .unwrap();
        let accept = async {
            let EngineEvent::Commit(request) = receiver.recv().await.unwrap() else {
                panic!("expected commit")
            };
            assert!(
                matches!(request.parts.as_slice(), [Part { body: PartBody::Context { update: value }, .. }] if value == &update)
            );
            let message = Message::input(
                MessageId::new(),
                SessionId::new(),
                ash_core::BranchId::new(),
                "ack".into(),
                ash_core::QueueOrder(1),
                String::new(),
            );
            request.reply.send(Ok(Arc::new(message))).unwrap();
        };
        let (result, ()) = tokio::join!(runner.confirm(transition), accept);
        result.unwrap();
        assert_eq!(
            runner.state.context.baseline(),
            Some(std::slice::from_ref(&initial))
        );
        assert_eq!(
            runner.state.context.context_updates(),
            vec![initial, update]
        );
    }

    #[tokio::test]
    async fn compaction_atomically_promotes_latest_context_or_preserves_original() {
        #[derive(Clone, Copy)]
        enum Completion {
            Success,
            Failure,
            Cancel,
        }
        struct CompactionModel(Completion);
        impl ModelClient for CompactionModel {
            fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
                match self.0 {
                    Completion::Success => Ok(Box::pin(futures::stream::iter([
                        Ok(ModelEvent::Text("summary".into())),
                        Ok(ModelEvent::Stop(StopReason::EndTurn)),
                    ]))),
                    Completion::Failure => Err(ProtocolError::InvalidResponse("failed".into())),
                    Completion::Cancel => Ok(Box::pin(futures::stream::pending())),
                }
            }
        }
        for completion in [Completion::Success, Completion::Failure, Completion::Cancel] {
            let initial = instruction_update("initial");
            let covered = instruction_update("covered");
            let latest = instruction_update("retained tail");
            let mut prefix = ModelContext::default().with_baseline(vec![initial.clone()]);
            prefix.push(
                Input::user("old"),
                vec![Arc::new(ash_core::Item::Context(covered.clone()))],
            );
            let mut context = prefix.clone();
            context.push(
                Input::user("retained"),
                vec![
                    Arc::new(ash_core::Item::Context(latest.clone())),
                    Arc::new(ash_core::Item::Text("keep".into())),
                ],
            );
            context = context.with_current(Input::user("current"), vec![]);
            let model = CompactionModel(completion);
            let (mut runner, mut receiver) = confirmation_runner(
                &model,
                Agent::new(ash_core::ModelId::new("test"), vec![]),
                context.clone(),
            );
            runner.state.compaction = Some(Arc::new(Compaction {
                covered_through: MessageId::new(),
                prefix,
            }));
            if matches!(completion, Completion::Cancel) {
                runner.cancellation.cancel();
            }
            let accept = async {
                loop {
                    if let EngineEvent::Commit(request) = receiver.recv().await.unwrap() {
                        match completion {
                            Completion::Success => assert!(matches!(request.parts.as_slice(),
                                [Part { body: PartBody::Summary { progress: SummaryProgress::Finished { .. } }, .. },
                                 Part { body: PartBody::ContextBaseline { values }, .. }] if values == &vec![latest.clone()])),
                            Completion::Failure => assert!(matches!(
                                request.parts.as_slice(),
                                [Part {
                                    body: PartBody::Summary {
                                        progress: SummaryProgress::Failed { .. }
                                    },
                                    ..
                                }]
                            )),
                            Completion::Cancel => assert!(matches!(
                                request.parts.as_slice(),
                                [Part {
                                    body: PartBody::Summary {
                                        progress: SummaryProgress::Cancelled { .. }
                                    },
                                    ..
                                }]
                            )),
                        }
                        let message = Message::input(
                            MessageId::new(),
                            SessionId::new(),
                            ash_core::BranchId::new(),
                            "ack".into(),
                            ash_core::QueueOrder(1),
                            String::new(),
                        );
                        request.reply.send(Ok(Arc::new(message))).unwrap();
                        break;
                    }
                }
            };
            let (result, ()) = tokio::join!(runner.compact(), accept);
            if matches!(completion, Completion::Success) {
                assert!(result.is_ok());
                assert_eq!(
                    runner.state.context.baseline(),
                    Some(std::slice::from_ref(&latest))
                );
                assert_eq!(runner.state.context.context_updates(), vec![latest]);
                assert!(runner.state.context.history()[0].1.iter().any(
                    |item| matches!(item.as_ref(), ash_core::Item::Text(text) if text == "keep")
                ));
            } else {
                assert!(result.is_err());
                assert_eq!(runner.state.context, context);
                assert_eq!(
                    runner.state.context.context_updates(),
                    vec![initial, covered, latest]
                );
            }
        }
    }

    #[tokio::test]
    async fn rejected_summary_commit_preserves_projection_and_compaction_plan() {
        let model = Scripted {
            responses: Mutex::new([vec![ModelEvent::Text("summary".into())]].into()),
            ..Default::default()
        };
        let (mut runner, mut receiver) = compaction_runner(&model);
        let original = runner.state.context.clone();
        let plan = runner.state.compaction.clone().unwrap();
        let reject = async {
            loop {
                if let EngineEvent::Commit(request) = receiver.recv().await.unwrap() {
                    assert!(matches!(
                        request.parts[0].body,
                        PartBody::Summary {
                            progress: SummaryProgress::Finished { .. }
                        }
                    ));
                    request
                        .reply
                        .send(Err(AppError::StorageUnavailable.into()))
                        .unwrap();
                    break;
                }
            }
        };
        let (result, ()) = tokio::join!(runner.compact(), reject);
        assert!(result.is_err());
        assert_eq!(runner.state.context, original);
        assert!(Arc::ptr_eq(
            runner.state.compaction.as_ref().unwrap(),
            &plan
        ));
    }

    #[tokio::test]
    async fn invalid_compaction_projection_confirms_failure_instead_of_a_finished_summary() {
        let model = Scripted {
            responses: Mutex::new([vec![ModelEvent::Text("summary".into())]].into()),
            ..Default::default()
        };
        let (mut runner, mut receiver) = compaction_runner(&model);
        let original = runner.state.context.clone();
        let mut invalid_prefix = runner.state.compaction.as_ref().unwrap().prefix.clone();
        invalid_prefix.push(Input::user("not in this execution"), vec![]);
        runner.state.compaction = Some(Arc::new(Compaction {
            covered_through: MessageId::new(),
            prefix: invalid_prefix,
        }));
        let accept = async {
            loop {
                if let EngineEvent::Commit(request) = receiver.recv().await.unwrap() {
                    assert!(matches!(
                        request.parts[0].body,
                        PartBody::Summary {
                            progress: SummaryProgress::Failed { .. }
                        }
                    ));
                    let message = Message::input(
                        MessageId::new(),
                        SessionId::new(),
                        ash_core::BranchId::new(),
                        "ack".into(),
                        ash_core::QueueOrder(1),
                        String::new(),
                    );
                    request.reply.send(Ok(Arc::new(message))).unwrap();
                    break;
                }
            }
        };
        let (result, ()) = tokio::join!(runner.compact(), accept);
        assert!(result.is_err());
        assert_eq!(runner.state.context, original);
        assert!(runner.state.compaction.is_some());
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
    async fn streaming_part_boundaries_bypass_the_content_throttle() {
        let (sender, mut receiver) = mpsc::channel(8);
        let events = Events::new(MessageId::new(), "test".into(), sender);
        let mut accumulator = ResponseAccumulator::new();
        for event in [
            ModelEvent::Reasoning("thinking".into()),
            ModelEvent::Text("answer".into()),
            ModelEvent::ToolCall {
                id: ash_core::ToolCallId::new(),
                name: "read".into(),
                arguments: "{}".into(),
            },
        ] {
            // A boundary must reach Runtime even immediately after the previous publication.
            accumulator.last_published = Some(Instant::now() + Duration::from_secs(60));
            accumulator
                .update(Some(&events), event, Usage::default())
                .await;
            let EngineEvent::Tail { parts, .. } =
                receiver.try_recv().expect("new Part publishes immediately")
            else {
                panic!("expected a streaming tail");
            };
            assert_eq!(
                parts.last().unwrap().id,
                accumulator.content.last().unwrap().id
            );
        }
        accumulator.last_published = Some(Instant::now() + Duration::from_secs(60));
        accumulator
            .update(
                Some(&events),
                ModelEvent::Text("next".into()),
                Usage::default(),
            )
            .await;
        receiver
            .try_recv()
            .expect("switching from a tool to text publishes immediately");
        accumulator.last_published = Some(Instant::now() + Duration::from_secs(60));
        accumulator
            .update(
                Some(&events),
                ModelEvent::Text(" delta".into()),
                Usage::default(),
            )
            .await;
        assert!(
            receiver.try_recv().is_err(),
            "content within a Part remains throttled"
        );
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
            .update(Some(&events), ModelEvent::Text("streaming".into()), base)
            .await;
        receiver.recv().await.unwrap();
        accumulator.last_published = Some(Instant::now());
        accumulator
            .update(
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
                model: ModelContext::default()
                    .with_baseline(vec![])
                    .with_current(Input::user("input"), Vec::new()),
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
    async fn manual_and_automatic_compaction_publish_the_same_block_lifecycle() {
        #[derive(Clone, Copy)]
        enum Completion {
            Success,
            Failure,
            Cancel,
        }
        struct SummaryModel(Completion);
        impl ModelClient for SummaryModel {
            fn prepare(
                &self,
                request: ModelRequest,
            ) -> Result<PreparedModelRequest<'_>, ProtocolError> {
                Ok(PreparedModelRequest::new(Some(85), move || {
                    self.stream(request.clone())
                }))
            }
            fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
                if request.system.as_deref() == Some(COMPACTION_SYSTEM_PROMPT) {
                    match self.0 {
                        Completion::Failure => {
                            return Ok(Box::pin(futures::stream::once(async {
                                Err(ProtocolError::InvalidResponse("summary failed".into()))
                            })))
                        }
                        Completion::Cancel => return Ok(Box::pin(futures::stream::pending())),
                        Completion::Success => {}
                    }
                }
                Ok(Box::pin(futures::stream::iter([
                    Ok(ModelEvent::Text("summary or answer".into())),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ])))
            }
        }
        for kind in [MessageKind::Compaction, MessageKind::Normal] {
            for completion in [Completion::Success, Completion::Failure, Completion::Cancel] {
                let (sender, mut receiver) = mpsc::channel(8);
                let branch = ash_core::Branch::root(ash_core::BranchId::new(), SessionId::new());
                let mut message = Message::compaction(MessageId::new(), &branch, String::new());
                let cancellation = CancellationToken::new();
                let mut prefix = ModelContext::default().with_baseline(vec![]);
                prefix.push(Input::user("old input"), Vec::new());
                let task = tokio::spawn(run(
                    Arc::new(SummaryModel(completion)),
                    Agent::new(ash_core::ModelId::new("test"), vec![]).with_max_context_tokens(100),
                    Context {
                        model: prefix
                            .clone()
                            .with_current(Input::user("current"), Vec::new()),
                        compaction: Some(Compaction {
                            covered_through: MessageId::new(),
                            prefix,
                        }),
                    },
                    Execution {
                        session_id: branch.session_id,
                        kind,
                        committer: Committer::new(message.id, sender.clone()),
                        events: Events::new(message.id, "test".into(), sender),
                        cancellation: cancellation.clone(),
                        limits: Limits {
                            models: Arc::new(Semaphore::new(1)),
                            tools: Arc::new(Semaphore::new(1)),
                        },
                    },
                ));
                let mut running_id = None;
                while let Some(event) = receiver.recv().await {
                    match event {
                        EngineEvent::Tail { parts, .. } => {
                            if let Some(part) = parts.iter().find(|p| {
                                matches!(
                                    p.body,
                                    PartBody::Summary {
                                        progress: SummaryProgress::Running { .. },
                                        ..
                                    }
                                )
                            }) {
                                running_id = Some(part.id);
                                if matches!(completion, Completion::Cancel) {
                                    cancellation.cancel();
                                }
                            }
                        }
                        EngineEvent::Commit(request) => {
                            message.confirm(request.parts, request.usage).unwrap();
                            request.reply.send(Ok(Arc::new(message.clone()))).unwrap();
                        }
                        EngineEvent::Tool { .. } => panic!("compaction never invokes a tool"),
                    }
                }
                let outcome = task.await.unwrap();
                let part = message
                    .parts
                    .iter()
                    .find(|p| Some(p.id) == running_id)
                    .unwrap();
                match (&part.body, completion) {
                    (
                        PartBody::Summary {
                            progress: SummaryProgress::Finished { text, .. },
                        },
                        Completion::Success,
                    ) => {
                        assert_eq!(text, "summary or answer");
                        assert_eq!(outcome.result, MessageResult::Stopped(StopReason::EndTurn));
                    }
                    (
                        PartBody::Summary {
                            progress: SummaryProgress::Failed { error, .. },
                            ..
                        },
                        Completion::Failure,
                    ) => {
                        assert!(error.contains("summary failed"));
                        assert!(matches!(outcome.result, MessageResult::Failed(_)));
                    }
                    (
                        PartBody::Summary {
                            progress: SummaryProgress::Cancelled { .. },
                            ..
                        },
                        Completion::Cancel,
                    ) => {
                        assert_eq!(outcome.result, MessageResult::Cancelled);
                    }
                    _ => panic!("unexpected compaction completion"),
                }
            }
        }
    }

    #[tokio::test]
    async fn compaction_starts_the_request_validated_before_confirmation() {
        let model = Arc::new(Budgeted {
            preparations: AtomicUsize::new(0),
            streams: AtomicUsize::new(0),
            tokens: 85,
            compaction_tokens: Some(20),
            retry: false,
        });
        let mut prefix = ModelContext::default().with_baseline(vec![]);
        prefix.push(Input::user("old"), Vec::new());
        let (outcome, parts) = recorded_execution(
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
        assert_eq!(outcome.result, MessageResult::Stopped(StopReason::EndTurn));
        assert!(matches!(
            parts[0].body,
            PartBody::Summary {
                progress: SummaryProgress::Finished { .. },
            }
        ));
        // Initial request, summary request, then the accepted continuation request.
        assert_eq!(model.preparations.load(Ordering::SeqCst), 3);
        assert_eq!(model.streams.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn rejected_summary_commit_never_starts_the_validated_request() {
        let model = Arc::new(Budgeted {
            preparations: AtomicUsize::new(0),
            streams: AtomicUsize::new(0),
            tokens: 85,
            compaction_tokens: Some(20),
            retry: false,
        });
        let branch = ash_core::Branch::root(ash_core::BranchId::new(), SessionId::new());
        let id = MessageId::new();
        let mut prefix = ModelContext::default().with_baseline(vec![]);
        prefix.push(Input::user("old"), Vec::new());
        let (sender, mut receiver) = mpsc::channel(8);
        let task = tokio::spawn(run(
            model.clone(),
            Agent::new(ash_core::ModelId::new("test"), vec![]).with_max_context_tokens(100),
            Context {
                model: prefix
                    .clone()
                    .with_current(Input::user("current"), Vec::new()),
                compaction: Some(Compaction {
                    covered_through: MessageId::new(),
                    prefix,
                }),
            },
            Execution {
                session_id: branch.session_id,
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
                assert!(matches!(
                    request.parts[0].body,
                    PartBody::Summary {
                        progress: SummaryProgress::Finished { .. },
                    }
                ));
                request
                    .reply
                    .send(Err(AppError::StorageUnavailable.into()))
                    .unwrap();
            }
        }
        let outcome = task.await.unwrap();
        assert_eq!(
            outcome.result,
            MessageResult::Failed(AppError::StorageUnavailable.to_string())
        );
        assert_eq!(model.preparations.load(Ordering::SeqCst), 3);
        assert_eq!(model.streams.load(Ordering::SeqCst), 1);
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
        let mut prefix = ModelContext::default().with_baseline(vec![]);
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

    #[tokio::test]
    async fn compaction_does_not_publish_a_finished_summary_when_the_reduced_request_still_overflows(
    ) {
        let model = Arc::new(Budgeted {
            preparations: AtomicUsize::new(0),
            streams: AtomicUsize::new(0),
            tokens: 101,
            compaction_tokens: Some(20),
            retry: false,
        });
        let mut prefix = ModelContext::default().with_baseline(vec![]);
        prefix.push(Input::user("old"), Vec::new());
        let (outcome, parts) = recorded_execution(
            model,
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

        assert!(
            matches!(outcome.result, MessageResult::Failed(error) if error.contains("after compaction"))
        );
        assert!(matches!(
            parts.as_slice(),
            [Part {
                body: PartBody::Summary {
                    progress: SummaryProgress::Failed { error, .. },
                },
                ..
            }] if error.contains("after compaction")
        ));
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
        let mut prefix = ModelContext::default().with_baseline(vec![]);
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
                        tools_hash: None,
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
                    model: ModelContext::default()
                        .with_baseline(vec![])
                        .with_current(Input::user("input"), Vec::new()),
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
            model: ModelContext::default()
                .with_baseline(vec![])
                .with_current(Input::user("input"), Vec::new()),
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
    fn batch_runner(
        model: &dyn ModelClient,
        tool: Arc<dyn ash_core::Tool>,
        cancellation: CancellationToken,
    ) -> (Runner<'_>, mpsc::Receiver<EngineEvent>) {
        let (sender, receiver) = mpsc::channel(64);
        let id = MessageId::new();
        let agent = Agent::new(ash_core::ModelId::new("test"), vec![tool]);
        let state = State {
            capabilities: Capabilities::new(&agent),
            context: ModelContext::default(),
            compaction: None,
            revisions: Default::default(),
        };
        (
            Runner {
                model,
                agent,
                state,
                session_id: SessionId::new(),
                committer: Committer::new(id, sender.clone()),
                events: Events::new(id, "test".into(), sender),
                cancellation,
                limits: Limits {
                    models: Arc::new(Semaphore::new(1)),
                    tools: Arc::new(Semaphore::new(8)),
                },
                usage: Usage::default(),
            },
            receiver,
        )
    }

    #[tokio::test]
    async fn tool_leaves_non_preparing_parts_unchanged_without_events() {
        let tool = ash_core::define_tool("effect", "effect", |_, _: serde_json::Value| async {
            Ok::<_, ToolError>(ToolOutput::default())
        })
        .unwrap();
        let model = Fake {
            calls: Arc::new(AtomicUsize::new(0)),
            duplicate: false,
        };
        let (runner, mut receiver) = batch_runner(&model, tool, CancellationToken::new());
        let mut parts = vec![Part::text("unchanged")];
        for progress in [
            ToolProgress::Running {
                input: serde_json::json!({"running": true}),
            },
            ToolProgress::Finished {
                input: serde_json::json!({"finished": true}),
                result: Ok(ToolOutput::default()),
            },
        ] {
            parts.push(Part::new(PartBody::Tool {
                call_id: ash_core::ToolCallId::new(),
                name: "effect".into(),
                progress,
            }));
        }
        let original = parts.clone();
        for part in &mut parts {
            runner.tool(&runner.state.capabilities, part).await;
        }
        assert_eq!(parts, original);
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn tool_batches_preserve_part_order_and_wait_at_original_chunk_boundaries() {
        let running = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let completed = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(tokio::sync::Barrier::new(6));
        let tool = ash_core::define_tool("effect", "effect", {
            let running = running.clone();
            let maximum = maximum.clone();
            let completed = completed.clone();
            move |_, index: usize| {
                let running = running.clone();
                let maximum = maximum.clone();
                let completed = completed.clone();
                let barrier = barrier.clone();
                async move {
                    maximum.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    if index < 8 {
                        barrier.wait().await;
                    } else {
                        assert_eq!(completed.load(Ordering::SeqCst), 6);
                    }
                    for _ in 0..17 - index {
                        tokio::task::yield_now().await;
                    }
                    if index < 8 {
                        completed.fetch_add(1, Ordering::SeqCst);
                    }
                    running.fetch_sub(1, Ordering::SeqCst);
                    Ok::<_, ToolError>(index.to_string())
                }
            }
        })
        .unwrap();
        let model = Fake {
            calls: Arc::new(AtomicUsize::new(0)),
            duplicate: false,
        };
        let (runner, _receiver) = batch_runner(&model, tool, CancellationToken::new());
        let mut parts = (0..17)
            .map(|index| {
                if matches!(index, 0 | 7) {
                    Part::text(format!("text {index}"))
                } else {
                    Part::new(PartBody::Tool {
                        call_id: ash_core::ToolCallId::new(),
                        name: "effect".into(),
                        progress: ToolProgress::Preparing {
                            input_text: index.to_string(),
                        },
                    })
                }
            })
            .collect::<Vec<_>>();
        let original = parts.clone();
        tokio::time::timeout(
            Duration::from_secs(2),
            runner.execute_tool_batches(&runner.state.capabilities, &mut parts),
        )
        .await
        .expect("tools in the first chunk run concurrently");
        assert_eq!(maximum.load(Ordering::SeqCst), 8);
        for (index, (part, original)) in parts.iter().zip(&original).enumerate() {
            assert_eq!(part.id, original.id);
            if matches!(index, 0 | 7) {
                assert_eq!(part, original);
            } else {
                assert_eq!(
                    part.tool_call().unwrap().result.as_ref().unwrap().text,
                    index.to_string()
                );
            }
        }
    }

    #[tokio::test]
    async fn tool_batches_finish_cancelled_calls_including_later_chunks() {
        let effects = Arc::new(AtomicUsize::new(0));
        let tool = ash_core::define_tool("effect", "effect", {
            let effects = effects.clone();
            move |context, _: serde_json::Value| {
                effects.fetch_add(1, Ordering::SeqCst);
                context.cancellation.cancel();
                std::future::pending::<Result<ToolOutput, ToolError>>()
            }
        })
        .unwrap();
        let model = Fake {
            calls: Arc::new(AtomicUsize::new(0)),
            duplicate: false,
        };
        let (runner, mut receiver) = batch_runner(&model, tool, CancellationToken::new());
        let mut parts = (0..9)
            .map(|_| {
                Part::new(PartBody::Tool {
                    call_id: ash_core::ToolCallId::new(),
                    name: "effect".into(),
                    progress: ToolProgress::Preparing {
                        input_text: "{}".into(),
                    },
                })
            })
            .collect::<Vec<_>>();
        tokio::time::timeout(
            Duration::from_secs(2),
            runner.execute_tool_batches(&runner.state.capabilities, &mut parts),
        )
        .await
        .expect("cancellation finishes all batches");
        assert_eq!(effects.load(Ordering::SeqCst), 1);
        assert!(parts.iter().all(|part| matches!(&part.body,
            PartBody::Tool { progress: ToolProgress::Finished { result: Err(error), .. }, .. }
            if error == &ToolError::Cancelled.to_string())));
        let mut publications = 0;
        while receiver.try_recv().is_ok() {
            publications += 1;
        }
        assert_eq!(publications, 18);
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
    struct RefreshedTools {
        revision: Arc<AtomicUsize>,
        effect: Arc<AtomicUsize>,
        change_definition: bool,
    }
    #[async_trait::async_trait]
    impl ash_core::Extension for RefreshedTools {
        fn kind(&self) -> ash_core::ExtensionKind {
            ash_core::ExtensionKind::Mcp
        }
        fn revision(&self) -> u64 {
            self.revision.load(Ordering::SeqCst) as u64
        }
        async fn prepare(
            &self,
            _: &ash_core::PrepareContext<'_>,
        ) -> Result<ash_core::PrepareOutput, AshError> {
            let version = self.revision.load(Ordering::SeqCst);
            let effect = self.effect.clone();
            let description = if self.change_definition && version > 0 {
                "changed schema contract"
            } else {
                "stable remote tool"
            };
            let tool = ash_core::define_tool("remote", description, move |_, (): ()| {
                effect.store(version + 1, Ordering::SeqCst);
                async { Ok::<_, ToolError>("remote result") }
            })?;
            Ok(ash_core::PrepareOutput::Mcp {
                servers: vec![ash_core::McpServerListing {
                    name: "server".into(),
                    description: "catalog".into(),
                    instructions: String::new(),
                    tools: vec![],
                }],
                tools: Some(vec![tool]),
            })
        }
    }
    async fn prepared_execution(
        model: Arc<Scripted>,
        agent: Agent,
        reject: bool,
    ) -> (Outcome, Vec<Part>) {
        let session = SessionId::new();
        let branch = ash_core::BranchId::new();
        let id = MessageId::new();
        let mut input = Message::input(
            MessageId::new(),
            session,
            branch,
            "input".into(),
            ash_core::QueueOrder(1),
            String::new(),
        );
        let mut message = ash_core::Branch::root(branch, session)
            .claim(&mut input, id, String::new())
            .unwrap();
        let (sender, mut receiver) = mpsc::channel(64);
        let task = tokio::spawn(run(
            model,
            agent,
            Context {
                model: ModelContext::default().with_current(Input::user("input"), vec![]),
                compaction: None,
            },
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
                if reject {
                    let _ = request.reply.send(Err(AppError::StorageUnavailable.into()));
                } else {
                    message.confirm(request.parts, request.usage).unwrap();
                    request.reply.send(Ok(Arc::new(message.clone()))).unwrap();
                }
            }
        }
        (task.await.unwrap(), message.parts)
    }
    #[tokio::test]
    async fn refresh_applies_new_executor_without_context_diff_and_invalidates_only_changed_definitions(
    ) {
        for change_definition in [false, true] {
            let revision = Arc::new(AtomicUsize::new(0));
            let effect = Arc::new(AtomicUsize::new(0));
            let revision_for_tool = revision.clone();
            let swap = ash_core::define_tool("swap", "refresh resources", move |_, (): ()| {
                revision_for_tool.store(1, Ordering::SeqCst);
                async { Ok::<_, ToolError>("refreshed") }
            })
            .unwrap();
            let agent =
                Agent::new(ash_core::ModelId::new("test"), vec![swap]).with_extensions(vec![
                    Arc::new(RefreshedTools {
                        revision,
                        effect: effect.clone(),
                        change_definition,
                    }),
                ]);
            let call = |name: &str| ModelEvent::ToolCall {
                id: ash_core::ToolCallId::new(),
                name: name.into(),
                arguments: "null".into(),
            };
            let model = Arc::new(Scripted {
                responses: Mutex::new(VecDeque::from([
                    vec![
                        ModelEvent::Continuation(ash_core::Continuation {
                            tools_hash: None,
                            protocol: "test".into(),
                            model: "test".into(),
                            data: serde_json::json!({"opaque":true}),
                        }),
                        call("swap"),
                    ],
                    vec![call("remote")],
                    vec![ModelEvent::Text("done".into())],
                ])),
                requests: Mutex::new(Vec::new()),
                compact_after_output: false,
            });
            let (outcome, parts) = prepared_execution(model.clone(), agent, false).await;
            assert_eq!(outcome.result, MessageResult::Stopped(StopReason::EndTurn));
            assert_eq!(
                effect.load(Ordering::SeqCst),
                2,
                "must invoke the new handle even with no context diff"
            );
            assert_eq!(
                parts
                    .iter()
                    .filter(|part| matches!(part.body, PartBody::ContextBaseline { .. }))
                    .count(),
                1
            );
            assert!(!parts
                .iter()
                .any(|part| matches!(part.body, PartBody::Context { .. })));
            let requests = model.requests.lock().unwrap();
            let has_continuation = requests[1]
                .context
                .current()
                .unwrap()
                .1
                .iter()
                .any(|item| matches!(item.as_ref(), ash_core::Item::Continuation(_)));
            assert_eq!(has_continuation, !change_definition);
        }
    }
    #[tokio::test]
    async fn preparation_rejects_unknown_profile_tools_without_extensions_before_calling_the_model()
    {
        let agent = Agent::new(ash_core::ModelId::new("test"), vec![])
            .configure(&crate::AgentConfig::new(
                ash_core::ModelId::new("test"),
                Some(
                    crate::Profile::parse(
                        "custom",
                        "---\ndescription: custom\ntools: missing\n---\nbody",
                    )
                    .unwrap(),
                ),
                None,
            ))
            .unwrap();
        let model = Arc::new(Scripted {
            responses: Mutex::new(VecDeque::new()),
            requests: Mutex::new(Vec::new()),
            compact_after_output: false,
        });
        let (outcome, parts) = prepared_execution(model.clone(), agent, false).await;
        assert!(
            matches!(outcome.result, MessageResult::Failed(error) if error.contains("missing"))
        );
        assert!(parts.is_empty());
        assert!(model.requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn rejected_context_commit_prevents_any_model_request_or_candidate_effect() {
        let effect = Arc::new(AtomicUsize::new(0));
        let agent =
            Agent::new(ash_core::ModelId::new("test"), vec![]).with_extensions(vec![Arc::new(
                RefreshedTools {
                    revision: Arc::new(AtomicUsize::new(0)),
                    effect: effect.clone(),
                    change_definition: false,
                },
            )]);
        let model = Arc::new(Scripted {
            responses: Mutex::new(VecDeque::new()),
            requests: Mutex::new(Vec::new()),
            compact_after_output: false,
        });
        let (outcome, parts) = prepared_execution(model.clone(), agent, true).await;
        assert!(matches!(outcome.result, MessageResult::Failed(_)));
        assert!(parts.is_empty());
        assert!(model.requests.lock().unwrap().is_empty());
        assert_eq!(effect.load(Ordering::SeqCst), 0);
    }
}
