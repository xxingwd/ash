use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use ash_core::{
    AshError, CancellationToken, Conversation, Input, Item, ModelClient, ModelEvent, ModelRequest,
    ModelStream, ProtocolError, SessionEvent, Step, StopReason, ToolCall, ToolCallId, ToolContext,
    ToolError, ToolOutput, ToolTimeout, Turn, TurnActivity, TurnId, TurnResult, TurnStats,
};
use futures::{future::join_all, StreamExt};
use tokio::sync::{mpsc, oneshot};
use tracing::debug;

use crate::{
    context::{estimate_request_tokens, estimate_tokens, needs_compaction},
    Agent,
};

const MAX_AGENT_OUTPUT_BYTES: usize = 64 * 1024;
const AGENT_OUTPUT_TAIL_BYTES: usize = 16 * 1024;
const AGENT_OUTPUT_TRUNCATION_NOTICE: &str = "\n... tool output truncated by the agent ...\n";
const MAX_RETRIES: u32 = 5;
const RETRY_BASE: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(10);
pub(crate) const COMPACTION_SYSTEM_PROMPT: &str = "You are an anchored context summarization assistant for coding sessions. Summarize only the supplied conversation history. Do not answer the conversation. Preserve exact technical details and respond in the conversation's language.";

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

pub(crate) struct EngineOutcome {
    pub(crate) turn: Arc<Turn>,
    pub(crate) summary: Option<String>,
    pub(crate) error: Option<AshError>,
}

pub(crate) struct StepCommit {
    pub(crate) step: Arc<Step>,
    pub(crate) reply: oneshot::Sender<Result<(), AshError>>,
}

#[derive(Clone)]
pub(crate) enum StepCommitter {
    Channel(mpsc::Sender<StepCommit>),
    #[cfg(test)]
    Immediate,
}

impl StepCommitter {
    pub(crate) fn channel() -> (Self, mpsc::Receiver<StepCommit>) {
        let (sender, receiver) = mpsc::channel(1);
        (Self::Channel(sender), receiver)
    }

    async fn commit(&self, step: Arc<Step>) -> Result<(), AshError> {
        let sender = match self {
            Self::Channel(sender) => sender,
            #[cfg(test)]
            Self::Immediate => return Ok(()),
        };
        let (reply, result) = oneshot::channel();
        sender
            .send(StepCommit { step, reply })
            .await
            .map_err(|_| ash_core::SessionError::Closed)?;
        result.await.map_err(|_| ash_core::SessionError::Closed)?
    }
}

pub(crate) struct TurnChannels {
    events: mpsc::Sender<SessionEvent>,
    committer: StepCommitter,
}

impl TurnChannels {
    pub(crate) const fn new(events: mpsc::Sender<SessionEvent>, committer: StepCommitter) -> Self {
        Self { events, committer }
    }

    #[cfg(test)]
    const fn immediate(events: mpsc::Sender<SessionEvent>) -> Self {
        Self {
            events,
            committer: StepCommitter::Immediate,
        }
    }
}

pub(crate) async fn run_turn(
    model: &dyn ModelClient,
    agent: &Agent,
    conversation: &Conversation,
    id: TurnId,
    input: impl Into<ash_core::SessionInput>,
    channels: TurnChannels,
    context: ToolContext,
) -> EngineOutcome {
    let input = input.into();
    let model_input = Arc::new(input.input());
    TurnRunner {
        model,
        agent: agent.clone(),
        conversation,
        id,
        input: Arc::new(input),
        model_input,
        events: channels.events,
        committer: channels.committer,
        context,
        steps: Vec::new(),
        stats: TurnStats::default(),
        pending_summary: None,
        last_context: None,
    }
    .run()
    .await
}

struct TurnRunner<'a> {
    model: &'a dyn ModelClient,
    agent: Agent,
    conversation: &'a Conversation,
    id: TurnId,
    input: Arc<ash_core::SessionInput>,
    model_input: Arc<Input>,
    events: mpsc::Sender<SessionEvent>,
    committer: StepCommitter,
    context: ToolContext,
    steps: Vec<Arc<Step>>,
    stats: TurnStats,
    pending_summary: Option<String>,
    last_context: Option<(u64, u64)>,
}

impl<'a> TurnRunner<'a> {
    async fn run(mut self) -> EngineOutcome {
        let (result, error) = match self.run_loop().await {
            Ok(result) => (result, None),
            Err(AshError::Cancelled) => (TurnResult::Cancelled, None),
            Err(error) => (TurnResult::Failed(error.to_string()), Some(error)),
        };
        let turn = Turn {
            id: self.id,
            input: Arc::unwrap_or_clone(self.input),
            steps: self.steps,
            result,
            stats: self.stats,
        };
        EngineOutcome {
            turn: Arc::new(turn),
            summary: self.pending_summary,
            error,
        }
    }

    async fn run_loop(&mut self) -> Result<TurnResult, AshError> {
        loop {
            if self.context.cancellation.is_cancelled() {
                return Ok(TurnResult::Cancelled);
            }
            let request = self.prepare_request().await?;

            let mut retries = 0;
            let response = loop {
                debug!(turn_id = %self.id, "calling model");
                let response = match request.stream() {
                    Ok(mut stream) => {
                        collect_response(
                            &mut stream,
                            Some((&self.events, self.id)),
                            &self.context.cancellation,
                        )
                        .await
                    }
                    Err(error) => ModelResponse::Failed {
                        error,
                        stats: TurnStats::default(),
                    },
                };
                let retry = matches!(&response, ModelResponse::Truncated { .. })
                    || matches!(&response, ModelResponse::Failed { error, .. } if retryable(error));
                self.record_stats(response.stats()).await;
                if !retry || retries >= MAX_RETRIES {
                    break response;
                }
                let delay = retry_delay(retries);
                send_event(&self.events, SessionEvent::Retrying { turn_id: self.id }).await;
                debug!(turn_id = %self.id, retries, ?delay, "retrying model call");
                tokio::select! {
                    biased;
                    () = self.context.cancellation.cancelled() => {
                        return Ok(TurnResult::Cancelled);
                    }
                    () = tokio::time::sleep(delay) => {}
                }
                retries += 1;
            };

            match response {
                ModelResponse::Cancelled { .. } => return Ok(TurnResult::Cancelled),
                ModelResponse::Failed { error, .. } => return Err(error.into()),
                ModelResponse::Truncated { content, .. } => {
                    self.commit_without_tools(content).await?;
                    return Ok(TurnResult::Truncated);
                }
                ModelResponse::Stopped {
                    content,
                    reason,
                    stats: _,
                } => {
                    if reason != StopReason::EndTurn || !has_tool_calls(&content) {
                        self.commit_without_tools(content).await?;
                        return Ok(TurnResult::Stopped(reason));
                    }
                    let step = self.execute_tools(content).await;
                    let yielding = step.tool_calls().any(|call| {
                        call.result
                            .as_ref()
                            .is_ok_and(|output| output.turn_control == ash_core::TurnControl::Yield)
                    });
                    self.commit_step(step).await?;
                    if self.context.cancellation.is_cancelled() {
                        return Ok(TurnResult::Cancelled);
                    }
                    if yielding {
                        return Ok(TurnResult::Yielded);
                    }
                }
            }
        }
    }

    fn request(&self) -> ModelRequest {
        ModelRequest {
            model: self.agent.model().clone(),
            session_id: Some(self.context.identity.root_id()),
            system: self.agent.system_prompt(),
            context: self.model_context(),
            tools: self.agent.tool_definitions(),
            max_tokens: None,
        }
    }

    fn model_context(&self) -> ash_core::ModelContext {
        self.pending_summary
            .as_ref()
            .map_or_else(
                || self.conversation.context(),
                |summary| self.conversation.context_with_summary(summary),
            )
            .with_current(Arc::clone(&self.model_input), self.steps.clone())
    }

    async fn prepare_request(&mut self) -> Result<ash_core::PreparedModelRequest<'a>, AshError> {
        let mut request = self.request();
        let mut prepared = self.model.prepare(request.clone())?;
        let mut tokens = prepared
            .estimated_tokens()
            .unwrap_or_else(|| request_tokens(self.model, request.view()));
        if self.pending_summary.is_none()
            && needs_compaction(tokens, self.agent.max_context_tokens())
        {
            let outcome = compact(
                self.model,
                &self.agent,
                self.conversation,
                self.context.identity.root_id(),
                &self.context.cancellation,
            )
            .await;
            self.record_stats(outcome.stats).await;
            if let Some(summary) = outcome.summary? {
                if let Some((context, compacted_tokens)) =
                    smaller_summary_context(self.model, &request, &summary)
                {
                    request.context = context;
                    prepared = self.model.prepare(request.clone())?;
                    tokens = compacted_tokens;
                    self.pending_summary = Some(summary);
                }
            }
        }

        self.publish_context(tokens).await;
        if tokens > self.agent.max_context_tokens() {
            return Err(AshError::Config(format!(
                "estimated request context {tokens} exceeds the {} token limit",
                self.agent.max_context_tokens()
            )));
        }
        Ok(prepared)
    }

    async fn publish_context(&mut self, tokens: usize) {
        let tokens = tokens as u64;
        let limit = self.agent.max_context_tokens() as u64;
        if self.last_context != Some((tokens, limit)) {
            self.last_context = Some((tokens, limit));
            send_event(
                &self.events,
                SessionEvent::Context {
                    turn_id: self.id,
                    tokens,
                    limit,
                },
            )
            .await;
        }
    }

    async fn record_stats(&mut self, delta: TurnStats) {
        self.stats = self.stats.saturating_add(delta);
        if delta.input_tokens > 0 || delta.output_tokens > 0 {
            self.publish_activity().await;
        }
    }

    /// Emit the current activity snapshot; consumers replace their view with
    /// the complete value instead of accumulating deltas.
    async fn publish_activity(&self) {
        let activity = TurnActivity {
            stats: self.stats,
            completed_tool_calls: self.completed_tool_calls(),
        };
        send_event(
            &self.events,
            SessionEvent::Activity {
                turn_id: self.id,
                activity,
            },
        )
        .await;
    }

    fn completed_tool_calls(&self) -> u64 {
        self.steps.iter().flat_map(|step| step.tool_calls()).count() as u64
    }

    async fn commit_without_tools(&mut self, content: Vec<ContentBlock>) -> Result<(), AshError> {
        let items = content
            .into_iter()
            .filter_map(|block| block.into_item(&mut std::iter::empty()))
            .collect::<Vec<_>>();
        self.commit_step(Step { items }).await
    }

    async fn commit_step(&mut self, step: Step) -> Result<(), AshError> {
        if step.items.is_empty() {
            return Ok(());
        }
        let has_tools = step.tool_calls().next().is_some();
        let step = Arc::new(step);
        self.committer.commit(Arc::clone(&step)).await?;
        self.agent.apply_step(&step)?;
        self.steps.push(Arc::clone(&step));
        if has_tools {
            self.publish_activity().await;
        }
        Ok(())
    }

    async fn execute_tools(&self, content: Vec<ContentBlock>) -> Step {
        const MAX_PARALLEL_TOOLS: usize = 8;

        let calls = content.iter().filter_map(|block| match block {
            ContentBlock::ToolCall {
                id,
                name,
                arguments,
            } => Some((id.clone(), name.clone(), arguments.clone())),
            ContentBlock::Text(_)
            | ContentBlock::Thought { .. }
            | ContentBlock::Continuation(_) => None,
        });
        let mut pending = calls
            .map(|(id, name, arguments)| self.execute_tool_call(id, name, arguments))
            .collect::<Vec<_>>();
        let mut results = Vec::with_capacity(pending.len());
        while !pending.is_empty() {
            let batch = pending.drain(..pending.len().min(MAX_PARALLEL_TOOLS));
            results.extend(join_all(batch).await);
        }
        let mut results = results.into_iter();
        let items = content
            .into_iter()
            .filter_map(|block| block.into_item(&mut results))
            .collect();
        Step { items }
    }

    async fn execute_tool_call(&self, id: ToolCallId, name: String, arguments: String) -> ToolCall {
        let parsed = serde_json::from_str::<serde_json::Value>(&arguments).map_err(|error| {
            ToolError::Execution(format!(
                "invalid arguments: invalid JSON: {error}. The tool was not executed. \
                 Send a new tool call with complete JSON arguments. \
                 The recorded arguments are {{}}; original arguments: {arguments}"
            ))
        });
        let arguments = parsed
            .as_ref()
            .cloned()
            .unwrap_or_else(|_| serde_json::json!({}));
        send_event(
            &self.events,
            SessionEvent::ToolStarted {
                turn_id: self.id,
                id: id.clone(),
                name: name.clone(),
                arguments: arguments.clone(),
            },
        )
        .await;
        let result = limit_tool_result(match parsed {
            Ok(arguments) => self.execute_tool(&name, arguments).await,
            Err(error) => Err(error),
        })
        .map_err(|error| error.to_string());
        send_event(
            &self.events,
            SessionEvent::ToolFinished {
                turn_id: self.id,
                id: id.clone(),
                result: result
                    .as_ref()
                    .map(|output| output.display_text())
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
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let Some(tool) = self.agent.tools().find(|tool| tool.name() == name) else {
            return Err(ToolError::Execution(format!("unknown tool: {name}")));
        };
        let timeout = match tool.timeout() {
            ToolTimeout::Session => Some(self.agent.tool_timeout()),
            ToolTimeout::Disabled => None,
        };
        let context = ToolContext {
            identity: self.context.identity,
            cancellation: self.context.cancellation.clone(),
            deadline: timeout.map(|timeout| Instant::now() + timeout),
        };
        context
            .run(async {
                let output = tool.execute(context.clone(), arguments).await?;
                self.agent.validate_output(&output)?;
                Ok(output)
            })
            .await?
    }
}

fn request_tokens(model: &dyn ModelClient, request: ash_core::ModelRequestRef<'_>) -> usize {
    model
        .estimate_request_tokens(request)
        .unwrap_or_else(|| estimate_request_tokens(request.system, request.context, request.tools))
}

pub(crate) fn smaller_summary_context(
    model: &dyn ModelClient,
    request: &ModelRequest,
    summary: &str,
) -> Option<(ash_core::ModelContext, usize)> {
    let context = request.context.clone().with_summary(summary.to_string());
    let after = request_tokens(
        model,
        ash_core::ModelRequestRef {
            context: &context,
            ..request.view()
        },
    );
    (after < request_tokens(model, request.view())).then_some((context, after))
}

pub(crate) struct CompactionOutcome {
    pub(crate) stats: TurnStats,
    pub(crate) summary: Result<Option<String>, AshError>,
}

pub(crate) async fn compact(
    model: &dyn ModelClient,
    agent: &Agent,
    conversation: &Conversation,
    session_id: ash_core::SessionId,
    cancellation: &CancellationToken,
) -> CompactionOutcome {
    let response = async {
        let Some(request) = compact_request(agent, conversation, session_id)? else {
            return Ok(None);
        };
        let mut stream = model.prepare(request)?.stream()?;
        Ok(Some(
            collect_response(&mut stream, None, cancellation).await,
        ))
    }
    .await;
    match response {
        Ok(Some(response)) => CompactionOutcome {
            stats: response.stats(),
            summary: summary_text(response).map(Some),
        },
        Ok(None) => CompactionOutcome {
            stats: TurnStats::default(),
            summary: Ok(None),
        },
        Err(error) => CompactionOutcome {
            stats: TurnStats::default(),
            summary: Err(error),
        },
    }
}

fn compact_request(
    agent: &Agent,
    conversation: &Conversation,
    session_id: ash_core::SessionId,
) -> Result<Option<ModelRequest>, AshError> {
    let Some(prompt) = conversation.compact_prompt() else {
        return Ok(None);
    };
    if estimate_tokens(COMPACTION_SYSTEM_PROMPT).saturating_add(estimate_tokens(&prompt))
        > agent.max_context_tokens()
    {
        return Err(AshError::Config(
            "conversation is too large to compact without dropping history".to_string(),
        ));
    }
    Ok(Some(ModelRequest {
        model: agent.model().clone(),
        session_id: Some(session_id),
        system: Some(COMPACTION_SYSTEM_PROMPT.to_string()),
        context: ash_core::ModelContext::default().with_current(Input::user(prompt), Vec::new()),
        tools: Vec::new(),
        max_tokens: None,
    }))
}

fn summary_text(response: ModelResponse) -> Result<String, AshError> {
    match response {
        ModelResponse::Stopped {
            content,
            reason: StopReason::EndTurn,
            ..
        } if !has_tool_calls(&content) => {
            let summary = content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text(text) if !text.trim().is_empty() => Some(text.as_str()),
                    ContentBlock::Text(_)
                    | ContentBlock::Thought { .. }
                    | ContentBlock::Continuation(_)
                    | ContentBlock::ToolCall { .. } => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            if summary.trim().is_empty() {
                return Err(ProtocolError::InvalidResponse(
                    "compaction model returned an empty summary".to_string(),
                )
                .into());
            }
            Ok(summary)
        }
        ModelResponse::Stopped { reason, .. } => Err(ProtocolError::InvalidResponse(format!(
            "compaction model stopped before completing the summary: {reason}"
        ))
        .into()),
        ModelResponse::Truncated { .. } => Err(ProtocolError::InvalidResponse(
            "compaction model returned a truncated summary".to_string(),
        )
        .into()),
        ModelResponse::Cancelled { .. } => Err(AshError::Cancelled),
        ModelResponse::Failed { error, .. } => Err(error.into()),
    }
}

async fn collect_response(
    stream: &mut ModelStream,
    events: Option<(&mpsc::Sender<SessionEvent>, TurnId)>,
    cancellation: &CancellationToken,
) -> ModelResponse {
    let mut accumulator = ResponseAccumulator::new();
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
            Ok(item) => accumulator.apply(events, item).await,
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

    async fn apply(
        &mut self,
        events: Option<(&mpsc::Sender<SessionEvent>, TurnId)>,
        event: ModelEvent,
    ) {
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
                if let Some((events, turn_id)) = events {
                    send_event(events, SessionEvent::Text { turn_id, text }).await;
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
                if let Some((events, turn_id)) = events {
                    send_event(events, SessionEvent::Thought { turn_id, text }).await;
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

async fn send_event(events: &mpsc::Sender<SessionEvent>, event: SessionEvent) {
    if let Err(error) = events.send(event).await {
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
    use std::{
        collections::VecDeque,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Mutex as StdMutex,
        },
    };

    use ash_core::{define_tool, ModelId};

    use super::*;

    struct MockModel {
        responses: StdMutex<VecDeque<Vec<Result<ModelEvent, ProtocolError>>>>,
        requests: StdMutex<Vec<ModelRequest>>,
    }

    struct PendingModel {
        started: tokio::sync::Notify,
    }

    #[derive(serde::Deserialize, schemars::JsonSchema)]
    struct ToolTestArgs {
        index: usize,
    }

    impl ModelClient for PendingModel {
        fn stream(&self, _request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            self.started.notify_one();
            Ok(Box::pin(futures::stream::pending()))
        }
    }

    impl MockModel {
        fn new(events: impl IntoIterator<Item = ModelEvent>) -> Self {
            Self {
                responses: StdMutex::new(VecDeque::from([events.into_iter().map(Ok).collect()])),
                requests: StdMutex::new(Vec::new()),
            }
        }
    }

    impl ModelClient for MockModel {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            self.requests.lock().unwrap().push(request);
            let response = self.responses.lock().unwrap().pop_front().unwrap();
            Ok(Box::pin(futures::stream::iter(response)))
        }
    }

    fn settled_turn(input: &str) -> Arc<Turn> {
        Arc::new(Turn {
            id: TurnId::new(),
            input: Input::user(input).into(),
            steps: Vec::new(),
            result: TurnResult::Stopped(StopReason::EndTurn),
            stats: TurnStats::default(),
        })
    }

    #[tokio::test]
    async fn next_request_and_capabilities_wait_for_step_commit_acknowledgement() {
        for accepted in [false, true] {
            let activate = define_tool("activate", "activate", |_, _: serde_json::Value| async {
                Ok(ToolOutput {
                    installed_tools: vec!["extra".into()],
                    ..Default::default()
                })
            })
            .unwrap();
            let extra = define_tool("extra", "extra", |_, _: serde_json::Value| async {
                Ok("extra")
            })
            .unwrap();
            let profile =
                crate::Profile::parse("test", "---\ndescription: test\ntools: activate\n---\ntest")
                    .unwrap();
            let agent = Agent::new(ModelId::new("model"), vec![activate, extra])
                .with_profile(profile)
                .unwrap();
            let model = MockModel {
                responses: StdMutex::new(VecDeque::from([
                    vec![
                        Ok(ModelEvent::ToolCall {
                            id: ToolCallId::new(),
                            name: "activate".into(),
                            arguments: "{}".into(),
                        }),
                        Ok(ModelEvent::Stop(StopReason::EndTurn)),
                    ],
                    vec![
                        Ok(ModelEvent::Text("done".into())),
                        Ok(ModelEvent::Stop(StopReason::EndTurn)),
                    ],
                ])),
                requests: StdMutex::new(Vec::new()),
            };
            let conversation = Conversation::new();
            let (events, _event_rx) = mpsc::channel(64);
            let (committer, mut commits) = StepCommitter::channel();
            let execution = run_turn(
                &model,
                &agent,
                &conversation,
                TurnId::new(),
                Input::user("activate"),
                TurnChannels::new(events, committer),
                ToolContext {
                    identity: ash_core::SessionIdentity::root(ash_core::SessionId::new()),
                    cancellation: CancellationToken::new(),
                    deadline: None,
                },
            );
            let acknowledgement = async {
                let commit = commits.recv().await.unwrap();
                {
                    let requests = model.requests.lock().unwrap();
                    assert_eq!(requests.len(), 1);
                    assert!(!requests[0].tools.iter().any(|tool| tool.name == "extra"));
                }
                if accepted {
                    commit.reply.send(Ok(())).unwrap();
                    let final_step = commits.recv().await.unwrap();
                    {
                        let requests = model.requests.lock().unwrap();
                        assert_eq!(requests.len(), 2);
                        assert!(requests[1].tools.iter().any(|tool| tool.name == "extra"));
                    }
                    final_step.reply.send(Ok(())).unwrap();
                } else {
                    commit
                        .reply
                        .send(Err(ash_core::SessionError::Closed.into()))
                        .unwrap();
                }
            };
            let (outcome, ()) = tokio::time::timeout(Duration::from_secs(1), async {
                tokio::join!(execution, acknowledgement)
            })
            .await
            .unwrap();
            assert_eq!(outcome.turn.steps.len(), if accepted { 2 } else { 0 });
            assert_eq!(
                model.requests.lock().unwrap().len(),
                if accepted { 2 } else { 1 }
            );
            assert_eq!(outcome.error.is_none(), accepted);
            assert!(!agent.tools().any(|tool| tool.name() == "extra"));
        }
    }

    #[tokio::test]
    async fn budget_checks_and_retries_reuse_one_prepared_request() {
        struct PreparedOnly {
            preparations: AtomicUsize,
            streams: AtomicUsize,
        }
        impl ModelClient for PreparedOnly {
            fn stream(&self, _: ModelRequest) -> Result<ash_core::ModelStream, ProtocolError> {
                panic!("runtime must use the prepared request")
            }
            fn estimate_request_tokens(&self, _: ash_core::ModelRequestRef<'_>) -> Option<usize> {
                panic!("runtime must use the prepared estimate")
            }
            fn prepare(
                &self,
                _: ModelRequest,
            ) -> Result<ash_core::PreparedModelRequest<'_>, ProtocolError> {
                self.preparations.fetch_add(1, Ordering::SeqCst);
                Ok(ash_core::PreparedModelRequest::new(Some(10), move || {
                    if self.streams.fetch_add(1, Ordering::SeqCst) == 0 {
                        return Err(ProtocolError::Request("transient failure".into()));
                    }
                    Ok(Box::pin(futures::stream::iter([Ok(ModelEvent::Stop(
                        StopReason::EndTurn,
                    ))])))
                }))
            }
        }
        let model = PreparedOnly {
            preparations: AtomicUsize::new(0),
            streams: AtomicUsize::new(0),
        };
        let agent = Agent::new(ModelId::new("model"), Vec::new());
        let (events, _) = mpsc::channel(64);
        let outcome = run_turn(
            &model,
            &agent,
            &Conversation::new(),
            TurnId::new(),
            Input::user("hello"),
            TurnChannels::immediate(events),
            ToolContext {
                identity: ash_core::SessionIdentity::root(ash_core::SessionId::new()),
                cancellation: CancellationToken::new(),
                deadline: None,
            },
        )
        .await;
        assert_eq!(
            outcome.turn.result,
            TurnResult::Stopped(StopReason::EndTurn)
        );
        assert_eq!(model.preparations.load(Ordering::SeqCst), 1);
        assert_eq!(model.streams.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn invalid_call_is_returned_to_model_without_execution_and_can_be_corrected() {
        let executions = Arc::new(AtomicUsize::new(0));
        let counter = executions.clone();
        let tool = define_tool("test", "test", move |_, _: ToolTestArgs| {
            counter.fetch_add(1, Ordering::SeqCst);
            async { Ok("executed".to_string()) }
        })
        .unwrap();
        let valid = |id: &str| ModelEvent::ToolCall {
            id: ToolCallId::from_provider(id),
            name: "test".into(),
            arguments: serde_json::json!({"index": 1}).to_string(),
        };
        let raw = "{\"index\":";
        let model = MockModel {
            responses: StdMutex::new(VecDeque::from([
                vec![
                    Ok(ModelEvent::ToolCall {
                        id: ToolCallId::from_provider("bad"),
                        name: "test".into(),
                        arguments: raw.into(),
                    }),
                    Ok(ModelEvent::ToolCall {
                        id: ToolCallId::from_provider("wrong-type"),
                        name: "test".into(),
                        arguments: serde_json::json!({"index": "bad"}).to_string(),
                    }),
                    Ok(valid("good")),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ],
                vec![
                    Ok(valid("corrected")),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ],
                vec![
                    Ok(ModelEvent::Text("done".into())),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ],
            ])),
            requests: StdMutex::new(Vec::new()),
        };
        let agent = Agent::new(ModelId::new("model"), vec![tool]);
        let (events, mut event_rx) = mpsc::channel(64);
        let outcome = run_turn(
            &model,
            &agent,
            &Conversation::new(),
            TurnId::new(),
            Input::user("run tools"),
            TurnChannels::immediate(events),
            ToolContext {
                identity: ash_core::SessionIdentity::root(ash_core::SessionId::new()),
                cancellation: CancellationToken::new(),
                deadline: None,
            },
        )
        .await;
        assert!(outcome.error.is_none());
        assert_eq!(
            outcome.turn.result,
            TurnResult::Stopped(StopReason::EndTurn)
        );
        assert_eq!(executions.load(Ordering::SeqCst), 2);
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        let (_, steps) = requests[1].context.current().unwrap();
        let calls = steps[0].tool_calls().collect::<Vec<_>>();
        assert_eq!(calls[0].id, ToolCallId::from_provider("bad"));
        assert_eq!(calls[0].arguments, serde_json::json!({}));
        let error = calls[0].result.as_ref().unwrap_err();
        assert!(error.contains("invalid arguments: invalid JSON"));
        assert!(error.contains("original arguments: {\"index\":"));
        assert!(calls[1]
            .result
            .as_ref()
            .unwrap_err()
            .starts_with("invalid arguments:"));
        assert!(calls[2].result.is_ok());
        let encoded = serde_json::to_string(&steps[0]).unwrap();
        let restored: Step = serde_json::from_str(&encoded).unwrap();
        assert_eq!(restored, *steps[0]);
        assert!(
            std::iter::from_fn(|| event_rx.try_recv().ok()).any(|event| {
                matches!(event, SessionEvent::ToolFinished { id, result: Err(_), .. }
                if id == ToolCallId::from_provider("bad"))
            })
        );
    }

    #[test]
    fn retry_delay_grows_and_caps() {
        for (attempt, seconds) in [1, 2, 4, 8, 10].into_iter().enumerate() {
            assert_eq!(retry_delay(attempt as u32), Duration::from_secs(seconds));
        }
    }

    #[tokio::test]
    async fn retries_reset_the_preview_before_publishing_the_next_attempt() {
        let model = MockModel {
            responses: StdMutex::new(VecDeque::from([
                vec![Ok(ModelEvent::Text("discarded".into()))],
                vec![
                    Ok(ModelEvent::Text("final".into())),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ],
            ])),
            requests: StdMutex::new(Vec::new()),
        };
        let (events, mut incoming) = mpsc::channel(64);
        let outcome = run_turn(
            &model,
            &Agent::new(ModelId::new("model"), Vec::new()),
            &Conversation::new(),
            TurnId::new(),
            Input::user("retry"),
            TurnChannels::immediate(events),
            ToolContext {
                identity: ash_core::SessionIdentity::root(ash_core::SessionId::new()),
                cancellation: CancellationToken::new(),
                deadline: None,
            },
        )
        .await;
        let mut preview = String::new();
        let mut resets = 0;
        while let Ok(event) = incoming.try_recv() {
            match event {
                SessionEvent::Text { text, .. } => preview.push_str(&text),
                SessionEvent::Retrying { .. } => {
                    preview.clear();
                    resets += 1;
                }
                _ => {}
            }
        }
        assert_eq!(resets, 1);
        assert_eq!(preview, "final");
        assert_eq!(outcome.turn.visible_text().as_deref(), Some("final"));
    }

    #[test]
    fn large_tool_output_keeps_valid_utf8_tail() {
        for source in [
            "a".repeat(MAX_AGENT_OUTPUT_BYTES),
            "中文".repeat(MAX_AGENT_OUTPUT_BYTES / "中文".len() + 1),
        ] {
            let output = limit_tool_output(source + "中文tail");
            assert!(output.len() <= MAX_AGENT_OUTPUT_BYTES);
            assert!(output.contains(AGENT_OUTPUT_TRUNCATION_NOTICE));
            assert!(output.ends_with("中文tail"));
        }
    }

    #[tokio::test]
    async fn truncated_response_drops_tools_but_keeps_reported_usage() {
        let mut stream: ModelStream = Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("partial".to_string())),
            Ok(ModelEvent::ToolCall {
                id: ToolCallId::from_provider("call"),
                name: "read".to_string(),
                arguments: serde_json::json!({}).to_string(),
            }),
            Ok(ModelEvent::Usage {
                input_tokens: 12,
                output_tokens: 3,
            }),
        ]));

        let response = collect_response(&mut stream, None, &CancellationToken::new()).await;

        let ModelResponse::Truncated { content, stats } = response else {
            panic!("expected truncated response");
        };
        assert!(matches!(content.as_slice(), [ContentBlock::Text(text)] if text == "partial"));
        assert_eq!(stats.input_tokens, 12);
        assert_eq!(stats.output_tokens, 3);
    }

    #[tokio::test]
    async fn usage_is_collected_once_per_response() {
        let mut stream: ModelStream = Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("answer".to_string())),
            Ok(ModelEvent::Usage {
                input_tokens: 12,
                output_tokens: 0,
            }),
            Ok(ModelEvent::Usage {
                input_tokens: 12,
                output_tokens: 0,
            }),
            Ok(ModelEvent::Usage {
                input_tokens: 0,
                output_tokens: 3,
            }),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ]));
        let response = collect_response(&mut stream, None, &CancellationToken::new()).await;

        assert!(matches!(
            response,
            ModelResponse::Stopped {
                reason: StopReason::EndTurn,
                ..
            }
        ));
        assert_eq!(response.stats().input_tokens, 12);
        assert_eq!(response.stats().output_tokens, 3);
    }

    #[tokio::test]
    async fn context_is_published_for_each_model_request() {
        let model = MockModel::new([ModelEvent::Stop(StopReason::EndTurn)]);
        let agent = Agent::new(ModelId::new("model"), Vec::new()).with_max_context_tokens(1_000);
        let (events, mut receiver) = mpsc::channel(8);
        let turn_id = TurnId::new();

        let outcome = run_turn(
            &model,
            &agent,
            &Conversation::new(),
            turn_id,
            Input::user("hello"),
            TurnChannels::immediate(events.clone()),
            ToolContext {
                identity: ash_core::SessionIdentity::root(ash_core::SessionId::new()),
                cancellation: CancellationToken::new(),
                deadline: None,
            },
        )
        .await;
        drop(events);

        let events = receiver.recv().await.expect("context event");
        assert!(matches!(
            events,
            SessionEvent::Context {
                turn_id: event_turn,
                tokens,
                limit: 1_000,
            } if event_turn == turn_id && tokens > 0
        ));
        assert_eq!(
            outcome.turn.result,
            TurnResult::Stopped(StopReason::EndTurn)
        );
    }

    #[tokio::test]
    async fn non_end_turn_never_executes_a_tool_call() {
        let model = MockModel::new([
            ModelEvent::Text("partial".to_string()),
            ModelEvent::ToolCall {
                id: ToolCallId::from_provider("call"),
                name: "read".to_string(),
                arguments: serde_json::json!({}).to_string(),
            },
            ModelEvent::Stop(StopReason::Other("unknown".to_string())),
        ]);
        let agent = Agent::new(ModelId::new("model"), Vec::new());
        let (events, _) = mpsc::channel(8);

        let outcome = run_turn(
            &model,
            &agent,
            &Conversation::new(),
            TurnId::new(),
            Input::user("hello"),
            TurnChannels::immediate(events),
            ToolContext {
                identity: ash_core::SessionIdentity::root(ash_core::SessionId::new()),
                cancellation: CancellationToken::new(),
                deadline: None,
            },
        )
        .await;

        assert_eq!(
            outcome.turn.result,
            TurnResult::Stopped(StopReason::Other("unknown".to_string()))
        );
        assert_eq!(outcome.turn.visible_text().as_deref(), Some("partial"));
        assert!(!outcome.turn.has_tools());
    }

    #[tokio::test]
    async fn bounds_parallel_tool_execution_without_reordering_results() {
        const TOOL_CALLS: usize = 10;
        const MAX_PARALLEL_TOOLS: usize = 8;

        let active = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let tool_active = Arc::clone(&active);
        let tool_maximum = Arc::clone(&maximum);
        let tool = define_tool("test", "test", move |_, args: ToolTestArgs| {
            let tool_active = Arc::clone(&tool_active);
            let tool_maximum = Arc::clone(&tool_maximum);
            let index = args.index;
            async move {
                let current = tool_active.fetch_add(1, Ordering::SeqCst) + 1;
                tool_maximum.fetch_max(current, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(10)).await;
                tool_active.fetch_sub(1, Ordering::SeqCst);
                Ok(index.to_string())
            }
        })
        .unwrap();
        let calls = (0..TOOL_CALLS)
            .map(|index| {
                Ok(ModelEvent::ToolCall {
                    id: ToolCallId::from_provider(format!("call-{index}")),
                    name: "test".to_string(),
                    arguments: serde_json::json!({ "index": index }).to_string(),
                })
            })
            .chain([Ok(ModelEvent::Stop(StopReason::EndTurn))])
            .collect::<Vec<_>>();
        let model = MockModel {
            responses: StdMutex::new(VecDeque::from([
                calls,
                vec![
                    Ok(ModelEvent::Text("complete".to_string())),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ],
            ])),
            requests: StdMutex::new(Vec::new()),
        };
        let agent = Agent::new(ModelId::new("model"), vec![tool]);
        let (events, mut event_rx) = mpsc::channel(64);
        let conversation = Conversation::new();
        let run = run_turn(
            &model,
            &agent,
            &conversation,
            TurnId::new(),
            Input::user("run tools"),
            TurnChannels::immediate(events),
            ToolContext {
                identity: ash_core::SessionIdentity::root(ash_core::SessionId::new()),
                cancellation: CancellationToken::new(),
                deadline: None,
            },
        );
        let outcome = run.await;
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert_eq!(maximum.load(Ordering::SeqCst), MAX_PARALLEL_TOOLS);
        for (index, call) in outcome.turn.tool_calls().enumerate() {
            assert!(matches!(&call.result, Ok(output) if output.text == index.to_string()));
        }
        assert_eq!(outcome.turn.tool_calls().count(), TOOL_CALLS);
        assert_eq!(outcome.turn.completed_tool_calls(), TOOL_CALLS as u64);
        let activities = std::iter::from_fn(|| event_rx.try_recv().ok())
            .filter_map(|event| match event {
                SessionEvent::Activity { activity, .. } => Some(activity),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(activities.len(), 1);
        assert_eq!(activities[0].completed_tool_calls, TOOL_CALLS as u64);
    }

    #[tokio::test]
    async fn activity_snapshots_match_the_final_turn_across_model_rounds() {
        let tool = define_tool("test", "test", |_, index: ToolTestArgs| async move {
            Ok(index.index.to_string())
        })
        .unwrap();
        let model = MockModel {
            responses: StdMutex::new(VecDeque::from([
                vec![
                    Ok(ModelEvent::ToolCall {
                        id: ToolCallId::from_provider("call-1"),
                        name: "test".to_string(),
                        arguments: serde_json::json!({ "index": 1 }).to_string(),
                    }),
                    Ok(ModelEvent::Usage {
                        input_tokens: 10,
                        output_tokens: 4,
                    }),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ],
                vec![
                    Ok(ModelEvent::ToolCall {
                        id: ToolCallId::from_provider("call-2"),
                        name: "test".to_string(),
                        arguments: serde_json::json!({ "index": 2 }).to_string(),
                    }),
                    Ok(ModelEvent::Usage {
                        input_tokens: 20,
                        output_tokens: 6,
                    }),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ],
                vec![
                    Ok(ModelEvent::Text("complete".to_string())),
                    Ok(ModelEvent::Usage {
                        input_tokens: 30,
                        output_tokens: 2,
                    }),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ],
            ])),
            requests: StdMutex::new(Vec::new()),
        };
        let agent = Agent::new(ModelId::new("model"), vec![tool]);
        let (events, mut event_rx) = mpsc::channel(64);

        let outcome = run_turn(
            &model,
            &agent,
            &Conversation::new(),
            TurnId::new(),
            Input::user("run tools"),
            TurnChannels::immediate(events),
            ToolContext {
                identity: ash_core::SessionIdentity::root(ash_core::SessionId::new()),
                cancellation: CancellationToken::new(),
                deadline: None,
            },
        )
        .await;

        let activities = std::iter::from_fn(|| event_rx.try_recv().ok())
            .filter_map(|event| match event {
                SessionEvent::Activity { activity, .. } => Some(activity),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(activities.len(), 5, "one per reported response and batch");
        let final_activity = TurnActivity {
            stats: outcome.turn.stats,
            completed_tool_calls: outcome.turn.completed_tool_calls(),
        };
        assert_eq!(*activities.last().unwrap(), final_activity);
        assert_eq!(activities[0].completed_tool_calls, 0);
        assert_eq!(activities[1].completed_tool_calls, 1);
        assert_eq!(activities[3].completed_tool_calls, 2);
    }

    #[tokio::test]
    async fn compaction_transport_failure_keeps_reported_usage() {
        let model = MockModel {
            responses: StdMutex::new(VecDeque::from([vec![
                Ok(ModelEvent::Usage {
                    input_tokens: 100,
                    output_tokens: 10,
                }),
                Err(ProtocolError::Request("connection lost".into())),
            ]])),
            requests: StdMutex::new(Vec::new()),
        };
        let mut conversation = Conversation::new();
        conversation.push(settled_turn("history"), None);
        let outcome = compact(
            &model,
            &Agent::new(ModelId::new("model"), Vec::new()),
            &conversation,
            ash_core::SessionId::new(),
            &CancellationToken::new(),
        )
        .await;
        assert!(matches!(
            outcome.summary,
            Err(AshError::Protocol(ProtocolError::Request(_)))
        ));
        assert_eq!(outcome.stats.input_tokens, 100);
        assert_eq!(outcome.stats.output_tokens, 10);
    }

    #[tokio::test]
    async fn cancelled_compaction_keeps_reported_usage() {
        struct CancelAfterUsage(CancellationToken);
        impl ModelClient for CancelAfterUsage {
            fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
                let token = self.0.clone();
                Ok(Box::pin(
                    futures::stream::iter([Ok(ModelEvent::Usage {
                        input_tokens: 100,
                        output_tokens: 10,
                    })])
                    .chain(futures::stream::once(async move {
                        token.cancel();
                        std::future::pending().await
                    })),
                ))
            }
        }
        let cancellation = CancellationToken::new();
        let mut conversation = Conversation::new();
        conversation.push(settled_turn("history"), None);
        let outcome = compact(
            &CancelAfterUsage(cancellation.clone()),
            &Agent::new(ModelId::new("model"), Vec::new()),
            &conversation,
            ash_core::SessionId::new(),
            &cancellation,
        )
        .await;
        assert!(matches!(outcome.summary, Err(AshError::Cancelled)));
        assert_eq!(outcome.stats.input_tokens, 100);
        assert_eq!(outcome.stats.output_tokens, 10);
    }

    #[tokio::test]
    async fn compact_request_has_only_the_fixed_prompt() {
        let model = MockModel::new([
            ModelEvent::Text("summary".to_string()),
            ModelEvent::Stop(StopReason::EndTurn),
        ]);
        let tool = define_tool("read", "read", |_, ()| async { Ok("unused") }).unwrap();
        let agent = Agent::new(ModelId::new("model"), vec![tool]);
        let mut conversation = Conversation::new();
        conversation.push(settled_turn("remember this"), None);

        let session_id = ash_core::SessionId::new();
        let result = compact(
            &model,
            &agent,
            &conversation,
            session_id,
            &CancellationToken::new(),
        )
        .await
        .summary
        .unwrap();

        assert_eq!(result, Some("summary".to_string()));
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.session_id, Some(session_id));
        assert_eq!(request.system.as_deref(), Some(COMPACTION_SYSTEM_PROMPT));
        assert!(request.tools.is_empty());
        assert_eq!(request.max_tokens, None);
        assert!(request.context.summary().is_none());
        assert!(request.context.turns().is_empty());
        let (input, steps) = request.context.current().unwrap();
        assert!(input.text().contains("remember this"));
        assert!(steps.is_empty());
    }

    #[tokio::test]
    async fn compact_rejects_tool_calls_even_with_end_turn() {
        let model = MockModel::new([
            ModelEvent::Text("summary".to_string()),
            ModelEvent::ToolCall {
                id: ToolCallId::from_provider("call"),
                name: "read".to_string(),
                arguments: serde_json::json!({}).to_string(),
            },
            ModelEvent::Stop(StopReason::EndTurn),
        ]);
        let agent = Agent::new(ModelId::new("model"), Vec::new());
        let mut conversation = Conversation::new();
        conversation.push(settled_turn("remember this"), None);

        assert!(compact(
            &model,
            &agent,
            &conversation,
            ash_core::SessionId::new(),
            &CancellationToken::new(),
        )
        .await
        .summary
        .is_err());
        assert_eq!(model.requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn cancellation_during_automatic_compaction_is_not_a_failure() {
        let model = PendingModel {
            started: tokio::sync::Notify::new(),
        };
        let agent = Agent::new(ModelId::new("model"), Vec::new()).with_max_context_tokens(1_000);
        let mut conversation = Conversation::new();
        conversation.push(settled_turn(&"x".repeat(3_200)), None);
        let cancellation = CancellationToken::new();
        let cancel = cancellation.clone();
        let (events, _) = mpsc::channel(8);
        let context = ToolContext {
            identity: ash_core::SessionIdentity::root(ash_core::SessionId::new()),
            cancellation,
            deadline: None,
        };

        let (outcome, ()) = tokio::join!(
            run_turn(
                &model,
                &agent,
                &conversation,
                TurnId::new(),
                Input::user("current"),
                TurnChannels::immediate(events),
                context,
            ),
            async {
                model.started.notified().await;
                cancel.cancel();
            }
        );

        assert_eq!(outcome.turn.result, TurnResult::Cancelled);
        assert!(outcome.error.is_none());
    }
}
