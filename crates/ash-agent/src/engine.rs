pub use crate::compaction::CompactionPlan;
#[cfg(test)]
use crate::compaction::SYSTEM_PROMPT as COMPACTION_SYSTEM_PROMPT;
use crate::{
    capabilities::Capabilities,
    compaction::{self, CompactionPressure},
    context::context_bytes,
    Agent,
};
use ash_core::{
    AppError, AshError, BudgetCheckpoint, CancellationToken, MessageId, MessageKind, MessageResult,
    ModelClient, ModelContext, ModelEvent, ModelRequest, ModelStream, ModelUsage, Part, PartBody,
    PartId, PreparedModelRequest, ProtocolError, ProviderData, RequestEstimate, RequestScope,
    SessionId, StopReason, SummaryProgress, ToolContext, ToolError, ToolOutput, ToolProgress,
    ToolTimeout, Usage,
};
use futures::{stream, StreamExt};
use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, OwnedSemaphorePermit, Semaphore};
mod channel;
mod inbox;
#[cfg(test)]
use ash_core::Input;
pub use channel::{channel, Receiver, Sender};
pub use inbox::{InboxInput, InputBatch};
#[cfg(test)]
use tokio::sync::mpsc;

pub(crate) const MAX_AGENT_OUTPUT_BYTES: usize = 64 * 1024;
const AGENT_OUTPUT_TAIL_BYTES: usize = 16 * 1024;
const AGENT_OUTPUT_TRUNCATION_NOTICE: &str = "\n... tool output truncated ...\n";
const MAX_RETRIES: u32 = 5;
/// Maximum time for each model-capacity acquisition, excluding preparation and the call itself.
pub const MODEL_CAPACITY_TIMEOUT: Duration = Duration::from_mins(2);

/// Capacity was unavailable; no model adapter was invoked for this admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("model capacity wait timed out after 120 seconds")]
pub struct ModelCapacityTimeout;

/// The caller supplied no remaining adapter attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("model adapter attempt allowance exhausted")]
pub struct ModelAttemptsExhausted;

/// Local execution counters, not provider delivery, billing, or a persistent usage ledger.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelCallStats {
    /// Calls to ModelClient::prepare, including candidate and summary requests.
    pub preparations: u64,
    /// Preparation calls that returned an error before any adapter invocation.
    pub preparation_failures: u64,
    /// Failed input/payload/gain checks; a candidate may be checked more than once.
    pub request_rejections: u64,
    /// Timed capacity acquisitions, including those that complete immediately.
    pub capacity_requests: u64,
    /// Total acquisition time, excluding preparation, calls, and retry backoff.
    /// Each wait is rounded down to milliseconds before saturating accumulation.
    pub capacity_wait_ms: u64,
    /// Acquisitions that expired, rather than being cancelled or closed.
    pub capacity_timeouts: u64,
    /// Calls to PreparedModelRequest::stream, including immediate errors and summary attempts.
    pub attempts: u64,
}
const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_mins(2);
const RETRY_BASE: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(10);
const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

pub enum EngineEvent {
    /// The prepared normal request is ready to stream. This confirms model-input
    /// projection, not network delivery; the host must atomically accept or reject it.
    AcceptInput {
        message_id: MessageId,
        reply: oneshot::Sender<Result<(), AshError>>,
    },
    Inbox {
        message_id: MessageId,
        reply: oneshot::Sender<Result<Option<InputBatch>, AshError>>,
    },
    CloseInbox {
        message_id: MessageId,
        reply: oneshot::Sender<Result<(), AshError>>,
    },
    Commit(CommitRequest),
    Stage {
        message_id: MessageId,
        parts: Arc<[Part]>,
    },
    Change {
        message_id: MessageId,
        changes: Vec<PartChange>,
        usage: Usage,
    },
    Inspect {
        message_id: MessageId,
        reply: oneshot::Sender<Result<Vec<Part>, AshError>>,
    },
    Tool {
        message_id: MessageId,
        part: Box<Part>,
    },
}
pub enum PartChange {
    Clear,
    Put(Box<Part>),
    Append {
        part_id: PartId,
        text: String,
    },
    FinishReasoning {
        part_id: PartId,
        elapsed_seconds: u64,
    },
}
#[derive(Clone)]
pub struct Events {
    message_id: MessageId,
    route: String,
    inbox: Option<inbox::Inbox>,
    tools_hash: Option<String>,
    sender: Sender,
}
impl Events {
    pub fn new(message_id: MessageId, route: String, sender: Sender) -> Self {
        Self {
            message_id,
            inbox: None,
            route,
            tools_hash: None,
            sender,
        }
    }
    pub fn with_inbox(mut self) -> Self {
        self.inbox = Some(inbox::Inbox::new(self.message_id, self.sender.clone()));
        self
    }
    async fn replace_parts(&self, parts: Vec<Part>, usage: Usage) {
        let changes = std::iter::once(PartChange::Clear)
            .chain(
                parts
                    .into_iter()
                    .map(|part| PartChange::Put(Box::new(part))),
            )
            .collect();
        self.change(changes, usage).await;
    }
    async fn change(&self, changes: Vec<PartChange>, usage: Usage) {
        let _ = self
            .sender
            .send(EngineEvent::Change {
                message_id: self.message_id,
                changes,
                usage,
            })
            .await;
    }
    async fn accept_input(&self, cancellation: &CancellationToken) -> Result<(), AshError> {
        let (reply, result) = oneshot::channel();
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(AshError::Cancelled),
            sent = self.sender.send(EngineEvent::AcceptInput { message_id: self.message_id, reply }) => {
                sent.map_err(|_| AppError::StorageUnavailable)?;
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => Err(AshError::Cancelled),
                    accepted = result => accepted.map_err(|_| AppError::StorageUnavailable)?,
                }
            }
        }
    }
    async fn inspect(&self) -> Result<Vec<Part>, AshError> {
        let (reply, result) = oneshot::channel();
        self.sender
            .send(EngineEvent::Inspect {
                message_id: self.message_id,
                reply,
            })
            .await
            .map_err(|_| AppError::StorageUnavailable)?;
        result.await.map_err(|_| AppError::StorageUnavailable)?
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
    pub part_ids: Vec<PartId>,
    pub usage: Usage,
    pub reply: oneshot::Sender<Result<Arc<[Part]>, AshError>>,
}
/// One owner, one outstanding commit; finishing consumes the capability.
pub struct Committer {
    message_id: MessageId,
    sender: Sender,
}
impl Committer {
    pub fn new(message_id: MessageId, sender: Sender) -> Self {
        Self { message_id, sender }
    }
    pub async fn commit(
        &mut self,
        parts: Vec<Part>,
        usage: Usage,
    ) -> Result<Arc<[Part]>, AshError> {
        let (reply, result) = oneshot::channel();
        let part_ids = parts.iter().map(|part| part.id).collect();
        self.sender
            .send(EngineEvent::Stage {
                message_id: self.message_id,
                parts: parts.into(),
            })
            .await
            .map_err(|_| AppError::StorageUnavailable)?;
        self.sender
            .send(EngineEvent::Commit(CommitRequest {
                message_id: self.message_id,
                part_ids,
                usage,
                reply,
            }))
            .await
            .map_err(|_| AppError::StorageUnavailable)?;
        result.await.map_err(|_| AppError::StorageUnavailable)?
    }
    pub fn finish(self, result: MessageResult, usage: Usage) -> ExecutionOutcome {
        ExecutionOutcome {
            message_id: self.message_id,
            result,
            usage,
        }
    }
}
pub struct ExecutionOutcome {
    pub message_id: MessageId,
    pub result: MessageResult,
    pub usage: Usage,
}
pub struct ExecutionContext {
    pub model: ModelContext,
    pub compaction: Option<CompactionPlan>,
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
/// Execution result plus the original typed failure, without changing persisted MessageResult.
pub struct ExecutionReport {
    pub outcome: ExecutionOutcome,
    pub error: Option<AshError>,
    /// Final local statistics, including failed or cancelled admission. Not persisted Usage.
    pub stats: ModelCallStats,
}

pub async fn run(
    model: Arc<dyn ModelClient>,
    agent: Agent,
    context: ExecutionContext,
    execution: Execution,
) -> ExecutionOutcome {
    run_with_failure(model, agent, context, execution)
        .await
        .outcome
}

/// Run the same engine as [`run`], retaining the original failure for embedded callers.
#[tracing::instrument(
    name = "execution",
    level = "debug",
    skip_all,
    fields(session_id = %execution.session_id, execution_id = %execution.committer.message_id)
)]
pub async fn run_with_failure(
    model: Arc<dyn ModelClient>,
    agent: Agent,
    context: ExecutionContext,
    execution: Execution,
) -> ExecutionReport {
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
    };
    let mut runner = Runner {
        initial_accepted: false,
        initial_permit: None,
        confirmed_tail: None,
        response_boundaries: Vec::new(),
        model: model.as_ref(),
        agent,
        state,
        session_id,
        committer,
        events,
        cancellation,
        limits,
        usage: Usage::default(),
        stats: ModelCallStats::default(),
    };
    let result = if kind == MessageKind::Compaction {
        runner
            .compact_manual()
            .await
            .map(|_| MessageResult::Stopped(StopReason::EndTurn))
    } else {
        async {
            runner.prepare(ash_core::PrepareBoundary::Start).await?;
            runner.run_loop().await
        }
        .await
    };
    let (result, error) = match result {
        Ok(result) => (result, None),
        Err(AshError::Cancelled) => (MessageResult::Cancelled, Some(AshError::Cancelled)),
        Err(error) => (MessageResult::Failed(error.to_string()), Some(error)),
    };
    ExecutionReport {
        outcome: runner.committer.finish(result, runner.usage),
        error,
        stats: runner.stats,
    }
}
struct Runner<'a> {
    initial_accepted: bool,
    initial_permit: Option<OwnedSemaphorePermit>,
    confirmed_tail: Option<PartId>,
    response_boundaries: Vec<PartId>,
    model: &'a dyn ModelClient,
    agent: Agent,
    state: State,
    session_id: SessionId,
    committer: Committer,
    events: Events,
    cancellation: CancellationToken,
    limits: Limits,
    usage: Usage,
    stats: ModelCallStats,
}

#[derive(Clone)]
struct State {
    capabilities: Capabilities,
    context: ModelContext,
    compaction: Option<Arc<CompactionPlan>>,
}

struct PreparedRequest<'a> {
    adapter: PreparedModelRequest<'a>,
    estimate: RequestEstimate,
    tokens: usize,
}

impl PreparedRequest<'_> {
    // A requested output preference is not necessarily the final wire reserve.
    fn wire_input_budget(&self, context_window: usize) -> usize {
        self.adapter.estimate().map_or(context_window, |estimate| {
            estimate.input_budget(context_window)
        })
    }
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
        mut parts: Vec<Part>,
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
            match &part.body {
                PartBody::ContextBaseline { values, system } => {
                    self.context.reset_baseline(values.clone(), system.clone())
                }
                PartBody::ResponseEnd { budget } => {
                    self.context.set_budget_checkpoint(budget.clone())
                }
                _ => {}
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
        let incompatible = self.context.history().iter()
            .flat_map(|(_, items)| items.iter())
            .chain(self.context.current().into_iter().flat_map(|(_, items)| items.iter()))
            .any(|item| matches!(item.as_ref(), ash_core::ModelItem::Continuation(data) if data.tools_hash.as_deref() != Some(hash.as_str())));
        // History-only transitions have no current exchange for a replay reset.
        // Successful compaction already invalidates continuations through its baseline.
        if incompatible && self.context.current().is_some() {
            parts.push(Part::new(PartBody::ContinuationReset));
            self.context
                .append_current([Arc::new(ash_core::ModelItem::ContinuationReset)])?;
        }
        self.validate()?;
        Ok(ValidatedTransition { parts, next: self })
    }

    fn validate(&self) -> Result<(), AshError> {
        crate::extension::validate_catalogs(&self.context.effective_context())?;
        if context_bytes(&self.context).saturating_add(self.context.system().map_or(0, str::len))
            > MAX_OUTPUT_BYTES
        {
            return Err(AppError::PayloadTooLarge.into());
        }
        Ok(())
    }
}

impl<'a> Runner<'a> {
    fn current_compaction(&self, budget: usize) -> Result<Option<Arc<CompactionPlan>>, AshError> {
        let context = &self.state.context;
        let count = compaction::execution_prefix_len(context, budget, |tail| {
            let mut request = self.request(tail.clone());
            request.tools.clear();
            Ok(ash_core::estimate_request_tokens(request.view()))
        })?;
        if let Some(count) = count {
            let (_, items) = context.current().ok_or(AppError::Conflict)?;
            let remaining = items[count..]
                .iter()
                .filter(|item| matches!(item.as_ref(), ash_core::ModelItem::ResponseEnd))
                .count();
            if let Some(index) = self.response_boundaries.len().checked_sub(remaining + 1) {
                return Ok(CompactionPlan::for_execution_prefix(
                    context,
                    self.committer.message_id,
                    self.response_boundaries[index],
                    count,
                )
                .map(Arc::new));
            }
            return Ok(None);
        }
        Ok(
            CompactionPlan::for_execution(context, self.committer.message_id, self.confirmed_tail)
                .map(Arc::new),
        )
    }

    async fn receive(&mut self) -> Result<Option<PreparedRequest<'a>>, AshError> {
        let Some(inbox) = &self.events.inbox else {
            return Ok(None);
        };
        let Some(batch) = inbox.receive().await? else {
            return Ok(None);
        };
        let mut compacted = false;
        loop {
            let (mut next, updates) = self
                .preparation(ash_core::PrepareBoundary::ModelRequest)
                .await?;
            next.context.append_current(batch.items())?;
            let mut parts = vec![batch.part()];
            parts.extend(
                updates
                    .into_iter()
                    .map(|update| Part::new(PartBody::Context { update })),
            );
            let max_context_tokens = self.agent.max_context_tokens();
            let admission = match next.transition(&self.agent, &self.events.route, parts) {
                Ok(transition) => {
                    let prepared = self.prepare_request(
                        self.request_with(&transition.next, transition.next.context.clone()),
                    )?;
                    let tokens = prepared.tokens;
                    let budget = prepared.estimate.input_budget(max_context_tokens);
                    let admitted = if tokens > budget {
                        Err(self.reject_request(
                            compaction::CompactionError::InputLimit { tokens, budget }.into(),
                        ))
                    } else {
                        self.check_payload(&prepared.adapter)
                    };
                    admitted
                        .map(|()| (transition, prepared))
                        .map_err(|error| (error, budget))
                }
                Err(error @ AshError::App(AppError::PayloadTooLarge)) => {
                    let estimate = RequestEstimate {
                        input_tokens: 0,
                        output_reserve: self.model.output_reserve(),
                        payload_bytes: None,
                        version: ash_core::REQUEST_ESTIMATE_VERSION,
                    };
                    Err((error, estimate.input_budget(max_context_tokens)))
                }
                Err(error) => return Err(error),
            };
            let (transition, prepared) = match admission {
                Ok(admitted) => admitted,
                Err((error, budget)) => {
                    if compacted {
                        return Err(error);
                    }
                    // Only confirmed content may be summarized. Keep the reserved batch
                    // unchanged and retry it against the smaller confirmed context.
                    let execution = self.current_compaction(budget)?;
                    self.state.compaction = CompactionPressure::Overflow
                        .select_plan(self.state.compaction.clone(), || execution);
                    if self.state.compaction.is_none() {
                        return Err(error);
                    }
                    self.compact().await?;
                    compacted = true;
                    continue;
                }
            };
            // This batch's complete model projection has passed preparation,
            // token admission and payload validation. Accept the initial input
            // before consuming supplements, retaining that real model permit
            // for the same first stream rather than waiting for capacity twice.
            let initial_permit = if !self.initial_accepted {
                let permit = self.acquire_model_permit().await?;
                self.events.accept_input(&self.cancellation).await?;
                self.initial_accepted = true;
                Some(permit)
            } else {
                None
            };
            if self.cancellation.is_cancelled() {
                return Err(AshError::Cancelled);
            }
            self.confirm(transition).await?;
            if initial_permit.is_some() {
                self.initial_permit = initial_permit;
            }
            return Ok(Some(prepared));
        }
    }

    async fn preparation(
        &self,
        boundary: ash_core::PrepareBoundary,
    ) -> Result<(State, Vec<ash_core::ContextRecord>), AshError> {
        self.preparation_for(&self.state, boundary).await
    }
    async fn preparation_for(
        &self,
        state: &State,
        boundary: ash_core::PrepareBoundary,
    ) -> Result<(State, Vec<ash_core::ContextRecord>), AshError> {
        let confirmed = state.context.effective_context();
        let working_directory = self.agent.working_directory();
        let context = ash_core::PrepareContext {
            session_id: self.session_id,
            message_id: self.committer.message_id,
            working_directory: &working_directory,
            cancellation: &self.cancellation,
            boundary,
        };
        let prepared =
            crate::extension::observe(&self.agent.sources(), &confirmed, &context).await?;
        let updates = confirmed.pending(&prepared.updates);
        let effective = confirmed.updated(&updates);
        crate::extension::validate_catalogs(&effective)?;
        let mut next = state.clone();
        next.capabilities
            .refresh(&self.agent, prepared.tools, &effective)?;
        Ok((next, updates))
    }
    async fn prepare(&mut self, boundary: ash_core::PrepareBoundary) -> Result<(), AshError> {
        let starting = matches!(boundary, ash_core::PrepareBoundary::Start);
        let (next, updates) = self.preparation(boundary).await?;
        if self.cancellation.is_cancelled() {
            return Err(AshError::Cancelled);
        }
        let definition_changed = starting
            && updates
                .iter()
                .any(|record| matches!(record.update.source(), "core" | "profile"));
        let parts = if self.state.context.baseline().is_none() || definition_changed {
            let values = self
                .state
                .context
                .effective_context()
                .updated(&updates)
                .into_updates();
            let system = ash_core::render_system(&values);
            vec![Part::new(PartBody::ContextBaseline { values, system })]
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
        self.request_with(&self.state, context)
    }
    fn request_with(&self, state: &State, context: ModelContext) -> ModelRequest {
        ModelRequest {
            model: self.agent.model().clone(),
            session_id: Some(self.session_id),
            system: context.system().map(str::to_owned),
            context,
            tools: state.capabilities.definitions(),
            max_tokens: None,
        }
    }
    fn prepare_request(
        &mut self,
        request: ModelRequest,
    ) -> Result<PreparedRequest<'a>, ProtocolError> {
        self.stats.preparations = self.stats.preparations.saturating_add(1);
        let result = prepare_request(self.model, request, &self.events.route);
        if result.is_err() {
            self.stats.preparation_failures = self.stats.preparation_failures.saturating_add(1);
        }
        tracing::debug!(
            phase = "model_prepared",
            preparation = self.stats.preparations,
            failed = result.is_err()
        );
        result
    }

    fn reject_request(&mut self, error: AshError) -> AshError {
        self.stats.request_rejections = self.stats.request_rejections.saturating_add(1);
        tracing::debug!(
            phase = "request_rejected",
            rejections = self.stats.request_rejections
        );
        error
    }

    fn check_payload(&mut self, prepared: &PreparedModelRequest<'_>) -> Result<(), AshError> {
        validate_payload(prepared).map_err(|error| self.reject_request(error))
    }

    async fn run_loop(&mut self) -> Result<MessageResult, AshError> {
        loop {
            if self.cancellation.is_cancelled() {
                return Err(AshError::Cancelled);
            }
            let request = match self.receive().await? {
                Some(prepared) => prepared,
                None => {
                    self.prepare(ash_core::PrepareBoundary::ModelRequest)
                        .await?;
                    self.prepare_request(self.request(self.state.context.clone()))?
                }
            };
            let budget = request.wire_input_budget(self.agent.max_context_tokens());
            let PreparedRequest {
                adapter, tokens, ..
            } = request;
            let pressure = compaction::pressure(tokens, budget);
            let execution = if pressure == CompactionPressure::Overflow
                || (pressure == CompactionPressure::Threshold && self.state.compaction.is_none())
            {
                self.current_compaction(budget)?
            } else {
                None
            };
            self.state.compaction =
                pressure.select_plan(self.state.compaction.clone(), || execution);
            let prepared =
                if pressure != CompactionPressure::None && self.state.compaction.is_some() {
                    drop(adapter);
                    self.compact_prepared(self.state.clone(), tokens, budget)
                        .await?
                } else {
                    if tokens > budget {
                        return Err(self.reject_request(
                            compaction::CompactionError::InputLimit { tokens, budget }.into(),
                        ));
                    }
                    adapter
                };
            let (response, sent_estimate, sent_scope) =
                self.conversation_response(prepared, budget).await?;
            match response {
                ModelResponse::Cancelled { .. } => return Err(AshError::Cancelled),
                ModelResponse::Failed { error, .. } => return Err(error),
                ModelResponse::Truncated { content, .. } => {
                    self.output(content, false, None).await?;
                    return Ok(MessageResult::Truncated);
                }
                ModelResponse::Stopped {
                    content,
                    reason,
                    observation,
                    ..
                } => {
                    let tools = reason == StopReason::EndTurn && has_tool_calls(&content);
                    let checkpoint = (reason == StopReason::EndTurn
                        && observation.is_calibratable())
                    .then(|| BudgetCheckpoint {
                        version: sent_estimate.version,
                        scope: sent_scope,
                        estimated_input: sent_estimate.input_tokens,
                        observed_input: observation.input_tokens.unwrap_or(0),
                    });
                    let yielded = self.output(content, tools, checkpoint).await?;
                    if self.cancellation.is_cancelled() {
                        return Err(AshError::Cancelled);
                    }
                    if yielded {
                        return Ok(MessageResult::Yielded);
                    }
                    if !tools {
                        if let Some(inbox) = &self.events.inbox {
                            inbox.close().await?;
                        }
                        return Ok(MessageResult::Stopped(reason));
                    }
                }
            }
        }
    }
    async fn conversation_response(
        &mut self,
        mut prepared: PreparedModelRequest<'a>,
        budget: usize,
    ) -> Result<(ModelResponse, RequestEstimate, RequestScope), AshError> {
        let mut recovered = false;
        loop {
            let sent = self.request(self.state.context.clone());
            let estimate = request_estimate(&sent, &prepared);
            let scope =
                RequestScope::capture(sent.view(), &self.events.route, prepared.budget_key());
            let response = self.call(prepared, true).await?;
            if matches!(
                &response,
                ModelResponse::Failed {
                    error: AshError::Protocol(ProtocolError::ContextLimit { .. }),
                    ..
                }
            ) && !recovered
            {
                let execution = self.current_compaction(budget)?;
                self.state.compaction = CompactionPressure::Overflow
                    .select_plan(self.state.compaction.clone(), || execution);
                if self.state.compaction.is_some() {
                    prepared = self.compact().await?;
                    recovered = true;
                    continue;
                }
            }
            return Ok((response, estimate, scope));
        }
    }

    async fn call(
        &mut self,
        prepared: PreparedModelRequest<'_>,
        stream_tail: bool,
    ) -> Result<ModelResponse, AshError> {
        let mut attempts_left = MAX_RETRIES as usize + 1;
        self.call_limited(prepared, stream_tail, &mut attempts_left)
            .await
    }

    async fn acquire_model_permit(&mut self) -> Result<OwnedSemaphorePermit, AshError> {
        self.stats.capacity_requests = self.stats.capacity_requests.saturating_add(1);
        tracing::debug!(phase = "capacity_wait");
        let started = tokio::time::Instant::now();
        let acquisition = tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => Err(AshError::Cancelled),
            result = tokio::time::timeout(MODEL_CAPACITY_TIMEOUT, self.limits.models.clone().acquire_owned()) => {
                match result {
                    Ok(Ok(permit)) => Ok(permit),
                    Ok(Err(_)) => Err(AppError::StorageUnavailable.into()),
                    Err(_) => {
                        self.stats.capacity_timeouts = self.stats.capacity_timeouts.saturating_add(1);
                        Err(AshError::Config(ModelCapacityTimeout.into()))
                    }
                }
            },
        };
        let elapsed = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.stats.capacity_wait_ms = self.stats.capacity_wait_ms.saturating_add(elapsed);
        tracing::debug!(
            phase = "capacity_resolved",
            acquired = acquisition.is_ok(),
            wait_ms = elapsed
        );
        acquisition
    }

    async fn call_limited(
        &mut self,
        prepared: PreparedModelRequest<'_>,
        stream_tail: bool,
        attempts_left: &mut usize,
    ) -> Result<ModelResponse, AshError> {
        let events = Events {
            tools_hash: Some(tools_hash(&self.state.capabilities.definitions())?),
            ..self.events.clone()
        };
        self.check_payload(&prepared)?;
        let mut attempt = 0;
        loop {
            if self.cancellation.is_cancelled() {
                return Err(AshError::Cancelled);
            }
            if *attempts_left == 0 {
                return Err(AshError::Config(ModelAttemptsExhausted.into()));
            }
            if stream_tail {
                self.events.replace_parts(Vec::new(), self.usage).await;
            }
            let permit = match if stream_tail {
                self.initial_permit.take()
            } else {
                None
            } {
                Some(permit) => permit,
                None => self.acquire_model_permit().await?,
            };
            if self.cancellation.is_cancelled() {
                return Err(AshError::Cancelled);
            }
            if stream_tail && !self.initial_accepted {
                self.events.accept_input(&self.cancellation).await?;
                self.initial_accepted = true;
            }
            if self.cancellation.is_cancelled() {
                return Err(AshError::Cancelled);
            }
            *attempts_left -= 1;
            self.stats.attempts = self.stats.attempts.saturating_add(1);
            // An adapter invocation is not proof of provider receipt or billing.
            tracing::debug!(
                phase = "model_attempt",
                attempt = self.stats.attempts,
                summary = !stream_tail
            );
            let response = match prepared.stream() {
                Ok(mut stream) => {
                    collect_response(
                        &mut stream,
                        &self.state.capabilities,
                        stream_tail.then_some(&events),
                        self.usage,
                        &self.cancellation,
                    )
                    .await
                }
                Err(error) => ModelResponse::Failed {
                    error: error.into(),
                    stats: Usage::default(),
                },
            };
            drop(permit);
            self.usage = self.usage.saturating_add(response.stats());
            let outcome = match &response {
                ModelResponse::Stopped { .. } => "stopped",
                ModelResponse::Truncated { .. } => "truncated",
                ModelResponse::Cancelled { .. } => "cancelled",
                ModelResponse::Failed { .. } => "failed",
            };
            tracing::debug!(
                phase = "model_returned",
                attempt = self.stats.attempts,
                outcome
            );
            if !should_retry(&response) || *attempts_left == 0 {
                return Ok(response);
            }
            if stream_tail {
                self.events.replace_parts(Vec::new(), self.usage).await;
            }
            tracing::debug!(phase = "retry_wait", attempt = self.stats.attempts);
            tokio::select! {
                _ = self.cancellation.cancelled() => return Err(AshError::Cancelled),
                _ = tokio::time::sleep(retry_delay(attempt)) => {},
            }
            attempt += 1;
        }
    }
    async fn output(
        &mut self,
        mut parts: Vec<Part>,
        execute: bool,
        checkpoint: Option<BudgetCheckpoint>,
    ) -> Result<bool, AshError> {
        reject_duplicate_tool_calls(&parts)?;
        parts.push(Part::new(PartBody::ResponseEnd { budget: checkpoint }));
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
                    parts.push(Part::new(PartBody::ContinuationReset));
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
            let tail = parts.last().map(|part| part.id);
            let new_boundaries = parts
                .iter()
                .filter_map(|part| {
                    matches!(part.body, PartBody::ResponseEnd { .. }).then_some(part.id)
                })
                .collect::<Vec<_>>();
            let retained = next
                .context
                .current()
                .map_or(0, |(_, items)| {
                    items
                        .iter()
                        .filter(|item| matches!(item.as_ref(), ash_core::ModelItem::ResponseEnd))
                        .count()
                })
                .saturating_sub(new_boundaries.len());
            self.committer.commit(parts, self.usage).await?;
            self.confirmed_tail = tail;
            let remove = self.response_boundaries.len().saturating_sub(retained);
            self.response_boundaries.drain(..remove);
            self.response_boundaries.extend(new_boundaries);
        }
        self.state = next;
        Ok(())
    }
    async fn tool(&self, capabilities: &Capabilities, part: &mut Part) {
        let PartBody::Tool {
            name,
            preview,
            progress,
            ..
        } = &mut part.body
        else {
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
        **preview = capabilities.preview(&name, &input);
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
        let PartBody::Tool {
            preview, progress, ..
        } = &mut part.body
        else {
            return;
        };
        if let Ok(output) = &result {
            capabilities.finish_preview(&name, preview, output);
            **preview = std::mem::take(preview.as_mut()).bounded();
        }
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
        let (tool, arguments) = capabilities.execution_tool(name, arguments)?;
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
                tracing::debug!(phase = "tool_attempt", %part_id);
                let result = tool
                    .execute(context.clone(), arguments)
                    .await
                    .and_then(|output| {
                        capabilities.validate_output(&self.agent, &output)?;
                        Ok(output)
                    });
                tracing::debug!(phase = "tool_returned", %part_id, failed = result.is_err());
                result
            })
            .await?
    }
    async fn compact_manual(&mut self) -> Result<PreparedModelRequest<'a>, AshError> {
        // Price the uncompressed request with the current tool schemas too. Pending
        // context is observed again after the summary; no candidate is installed here.
        let (next, _) = self
            .preparation(ash_core::PrepareBoundary::ModelRequest)
            .await?;
        self.compact_state(next).await
    }

    async fn compact(&mut self) -> Result<PreparedModelRequest<'a>, AshError> {
        self.compact_state(self.state.clone()).await
    }

    async fn compact_state(&mut self, state: State) -> Result<PreparedModelRequest<'a>, AshError> {
        let request = self.request_with(&state, state.context.clone());
        let PreparedRequest {
            adapter,
            estimate,
            tokens,
        } = self.prepare_request(request)?;
        let budget = estimate.input_budget(self.agent.max_context_tokens());
        drop(adapter);
        self.compact_prepared(state, tokens, budget).await
    }

    async fn compact_prepared(
        &mut self,
        state: State,
        before: usize,
        budget: usize,
    ) -> Result<PreparedModelRequest<'a>, AshError> {
        // A summary is a different request and must obtain its own capacity.
        // Do not keep the initial conversation permit across its model call.
        drop(self.initial_permit.take());
        let plan = state
            .compaction
            .clone()
            .ok_or_else(|| AshError::Config("no complete history prefix to compact".into()))?;
        let started = Instant::now();
        let mut part = Part::new(PartBody::Summary {
            progress: SummaryProgress::Running {
                started_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            },
        });
        self.events
            .replace_parts(vec![part.clone()], self.usage)
            .await;
        let result = async {
            let summary = self.compact_text(&plan, budget).await?;
            let mut candidate = state;
            // Apply the saved coverage cursor before rebasing context: rebasing
            // removes Context items and must not change an execution prefix's indices.
            candidate.context = plan.apply(candidate.context, summary.clone())?;
            candidate.compaction = None;
            // The summary call can outlive dynamic source changes. Observe them
            // against the candidate, then confirm refreshed tools and baseline together.
            let (mut next, updates) = self
                .preparation_for(&candidate, ash_core::PrepareBoundary::ModelRequest)
                .await?;
            let values = next
                .context
                .effective_context()
                .updated(&updates)
                .into_updates();
            let system = ash_core::render_system(&values);
            next.context.reset_baseline(values, system);
            self.compacted_state(next, &summary, before)
                .map(|(next, prepared)| (summary, next, prepared))
        }
        .await;
        let elapsed_seconds = started.elapsed().as_secs();
        let (covered_through, covered_part) = match plan.covered {
            ash_core::TurnCursor::EndOfTurn { turn_id } => {
                (MessageId::from(uuid::Uuid::from(turn_id)), None)
            }
            ash_core::TurnCursor::ThroughItem { turn_id, item_id } => (
                MessageId::from(uuid::Uuid::from(turn_id)),
                Some(PartId::from(uuid::Uuid::from(item_id))),
            ),
        };
        let progress = match &result {
            Ok((text, _, _)) => SummaryProgress::Finished {
                text: text.clone(),
                covered_part,
                covered_through,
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
                    system: next.context.system().unwrap_or_default().to_owned(),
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
        &mut self,
        next: State,
        summary: &str,
        before: usize,
    ) -> Result<(State, PreparedModelRequest<'a>), AshError> {
        next.validate()?;
        let request = self.prepare_request(self.request_with(&next, next.context.clone()))?;
        let budget = request.wire_input_budget(self.agent.max_context_tokens());
        let PreparedRequest {
            adapter, tokens, ..
        } = request;
        self.check_payload(&adapter)?;
        compaction::validate_gain(before, tokens, budget).map_err(|error| {
            let request = self.request_with(&next, next.context.clone());
            let fixed = ash_core::estimate_request_tokens(ash_core::ModelRequestRef {
                context: &ModelContext::default(),
                ..request.view()
            });
            let summary_tokens = summary.len().div_ceil(4);
            self.reject_request(AshError::config(
                format!("candidate input {tokens}, budget {budget}; approximate fixed system/tools {fixed}, summary text {summary_tokens}; retained content and protocol overhead fill the remainder"),
                error,
            ))
        })?;
        Ok((next, adapter))
    }
    async fn compact_text(
        &mut self,
        plan: &CompactionPlan,
        budget: usize,
    ) -> Result<String, AshError> {
        let mut attempts_left = compaction::MAX_SUMMARY_ATTEMPTS;
        let mut previous_prompt = None;
        let mut last_error = None;
        for step in 0..compaction::MAX_SUMMARY_ATTEMPTS {
            if attempts_left == 0 {
                break;
            }
            let request = plan.summary_request_with_budget(
                self.agent.model().clone(),
                self.session_id,
                budget,
                step,
            )?;
            let prompt = request.context.current().map(|(input, _)| input.text());
            if prompt == previous_prompt {
                continue;
            }
            previous_prompt = prompt;
            let request = self.prepare_request(request)?;
            let limit = request.wire_input_budget(self.agent.max_context_tokens());
            let PreparedRequest {
                adapter, tokens, ..
            } = request;
            if tokens > limit {
                last_error = Some(
                    self.reject_request(
                        compaction::CompactionError::InputLimit {
                            tokens,
                            budget: limit,
                        }
                        .into(),
                    ),
                );
                continue;
            }
            if let Err(error) = self.check_payload(&adapter) {
                last_error = Some(error);
                continue;
            }
            let response = self
                .call_limited(adapter, false, &mut attempts_left)
                .await?;
            match response {
                ModelResponse::Failed {
                    error: error @ AshError::Protocol(ProtocolError::ContextLimit { .. }),
                    ..
                } => last_error = Some(error),
                response => return summary_text(response),
            }
        }
        Err(last_error.unwrap_or_else(|| compaction::CompactionError::AttemptsExhausted.into()))
    }
}
fn validate_payload(prepared: &PreparedModelRequest<'_>) -> Result<(), AshError> {
    if prepared
        .estimate()
        .and_then(|estimate| estimate.payload_bytes)
        .is_some_and(|bytes| bytes > MAX_OUTPUT_BYTES)
    {
        return Err(AppError::PayloadTooLarge.into());
    }
    Ok(())
}

fn tools_hash(tools: &[ash_core::ToolDefinition]) -> Result<String, AshError> {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(tools).map_err(|error| AshError::Config(error.into()))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}
fn request_estimate(
    request: &ModelRequest,
    prepared: &PreparedModelRequest<'_>,
) -> RequestEstimate {
    prepared.estimate().unwrap_or_else(|| RequestEstimate {
        input_tokens: ash_core::estimate_request_tokens(request.view()),
        output_reserve: request.max_tokens,
        payload_bytes: None,
        version: ash_core::REQUEST_ESTIMATE_VERSION,
    })
}

fn prepare_request<'a>(
    model: &'a dyn ModelClient,
    request: ModelRequest,
    route: &str,
) -> Result<PreparedRequest<'a>, ProtocolError> {
    let prepared = model.prepare(request.clone())?;
    let estimate = request_estimate(&request, &prepared);
    let tokens = request
        .context
        .budget_checkpoint()
        .and_then(|checkpoint| {
            checkpoint.calibrated_tokens(request.view(), route, prepared.budget_key(), estimate)
        })
        .unwrap_or(estimate.input_tokens);
    Ok(PreparedRequest {
        adapter: prepared,
        estimate,
        tokens,
    })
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
        ModelResponse::Failed { error, .. } => Err(error),
        ModelResponse::Cancelled { .. } => Err(AshError::Cancelled),
        _ => Err(ProtocolError::InvalidResponse("incomplete compaction response".into()).into()),
    }
}
enum ModelResponse {
    Stopped {
        content: Vec<Part>,
        reason: StopReason,
        stats: Usage,
        observation: ModelUsage,
    },
    Truncated {
        content: Vec<Part>,
        stats: Usage,
    },
    Cancelled {
        stats: Usage,
    },
    Failed {
        error: AshError,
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
    capabilities: &Capabilities,
    events: Option<&Events>,
    base_usage: Usage,
    cancellation: &CancellationToken,
) -> ModelResponse {
    let mut accumulator = ResponseAccumulator::new(capabilities);
    let mut bytes = 0usize;
    loop {
        let next = tokio::select! {biased; ()=cancellation.cancelled()=>return accumulator.finish(ResponseEnd::Cancelled),next=stream.next()=>next};
        let end = match next {
            None => ResponseEnd::Eof,
            Some(Ok(ModelEvent::Stop(reason))) => ResponseEnd::Stopped(reason),
            Some(item) => match item {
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
                            ProtocolError::InvalidResponse("model output limit exceeded".into())
                                .into(),
                        ));
                    }
                    if let Err(error) = accumulator.update(events, item, base_usage).await {
                        return accumulator.finish(ResponseEnd::Failed(error.into()));
                    }
                    continue;
                }
                Err(error) => return accumulator.finish(ResponseEnd::Failed(error.into())),
            },
        };
        if let Err(error) = accumulator.complete(events, base_usage).await {
            return accumulator.finish(ResponseEnd::Failed(error));
        }
        return accumulator.finish(end);
    }
}

enum ResponseEnd {
    Stopped(StopReason),
    Eof,
    Cancelled,
    Failed(AshError),
}
struct ResponseAccumulator<'a> {
    capabilities: &'a Capabilities,
    content: Vec<Part>,
    thought_started_at: Option<Instant>,
    first_output_at: Option<Instant>,
    current: Option<(PartId, StreamPart)>,
    observation: ModelUsage,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum StreamPart {
    Text,
    Reasoning,
}
impl<'a> ResponseAccumulator<'a> {
    fn new(capabilities: &'a Capabilities) -> Self {
        Self {
            capabilities,
            content: Vec::new(),
            thought_started_at: None,
            first_output_at: None,
            current: None,
            observation: ModelUsage::default(),
        }
    }
    async fn update(
        &mut self,
        events: Option<&Events>,
        mut event: ModelEvent,
        base_usage: Usage,
    ) -> Result<(), ProtocolError> {
        if let ModelEvent::Continuation(data) = &mut event {
            data.tools_hash = events.and_then(|events| events.tools_hash.clone());
        }
        let changes = self.changes(event, events.map_or("", |events| events.route.as_str()));
        self.publish(events, changes, base_usage).await
    }
    fn changes(&mut self, event: ModelEvent, route: &str) -> Vec<PartChange> {
        let mut changes = Vec::new();
        let reasoning = matches!(event, ModelEvent::Reasoning(_));
        if !matches!(event, ModelEvent::Reasoning(_) | ModelEvent::Usage(_)) {
            self.end_stream_thought(&mut changes);
        }
        match event {
            ModelEvent::Text(text) | ModelEvent::Reasoning(text) => {
                self.first_output_at.get_or_insert_with(Instant::now);
                // A running thought is the only reasoning block which accepts more text.
                let kind = if reasoning {
                    StreamPart::Reasoning
                } else {
                    StreamPart::Text
                };
                self.append_stream(text, kind, &mut changes);
            }
            ModelEvent::ToolCall {
                id,
                name,
                arguments,
            } => {
                self.first_output_at.get_or_insert_with(Instant::now);
                let preview = serde_json::from_str(&arguments)
                    .map(|input| self.capabilities.preview(&name, &input))
                    .unwrap_or_default();
                let part = Part::new(PartBody::Tool {
                    preview: Box::new(preview),
                    call_id: id,
                    name,
                    progress: ToolProgress::Preparing {
                        input_text: arguments,
                    },
                });
                self.current = None;
                changes.push(PartChange::Put(Box::new(part)));
            }
            ModelEvent::Continuation(data) => {
                let part = Part {
                    id: PartId::new(),
                    body: PartBody::Reasoning {
                        text: String::new(),
                        elapsed_seconds: 0,
                    },
                    provider: Some(ProviderData {
                        tools_hash: data.tools_hash,
                        route: route.into(),
                        protocol: data.protocol,
                        model: data.model,
                        data: data.data,
                    }),
                };
                self.current = None;
                changes.push(PartChange::Put(Box::new(part)));
            }
            ModelEvent::Usage(snapshot) => self.observation.merge(snapshot),
            ModelEvent::Stop(_) => {}
        }
        changes
    }
    async fn publish(
        &mut self,
        events: Option<&Events>,
        changes: Vec<PartChange>,
        base_usage: Usage,
    ) -> Result<(), ProtocolError> {
        if let Some(events) = events {
            events
                .change(changes, base_usage.saturating_add(self.stats()))
                .await;
        } else {
            for change in changes {
                self.apply_local(change)?;
            }
        }
        Ok(())
    }
    fn apply_local(&mut self, change: PartChange) -> Result<(), ProtocolError> {
        match change {
            PartChange::Clear => self.content.clear(),
            PartChange::Put(part) => self.content.push(*part),
            PartChange::Append { part_id, text } => {
                let part = self
                    .content
                    .last_mut()
                    .filter(|part| part.id == part_id)
                    .ok_or_else(|| {
                        ProtocolError::InvalidResponse("append target is not current".into())
                    })?;
                match &mut part.body {
                    PartBody::Text { text: current }
                    | PartBody::Reasoning { text: current, .. } => current.push_str(&text),
                    _ => {
                        return Err(ProtocolError::InvalidResponse(
                            "append target is not text".into(),
                        ))
                    }
                }
            }
            PartChange::FinishReasoning {
                part_id,
                elapsed_seconds,
            } => {
                let part = self
                    .content
                    .last_mut()
                    .filter(|part| part.id == part_id)
                    .ok_or_else(|| {
                        ProtocolError::InvalidResponse("reasoning target is not current".into())
                    })?;
                let PartBody::Reasoning {
                    elapsed_seconds: elapsed,
                    ..
                } = &mut part.body
                else {
                    return Err(ProtocolError::InvalidResponse(
                        "reasoning target has wrong kind".into(),
                    ));
                };
                *elapsed = elapsed_seconds;
            }
        }
        Ok(())
    }
    fn append_stream(&mut self, text: String, kind: StreamPart, changes: &mut Vec<PartChange>) {
        if let Some((part_id, _)) = self.current.filter(|(_, previous)| {
            *previous == kind
                && (kind != StreamPart::Reasoning || self.thought_started_at.is_some())
        }) {
            changes.push(PartChange::Append { part_id, text });
            return;
        }
        let body = match kind {
            StreamPart::Reasoning => {
                self.thought_started_at = Some(Instant::now());
                PartBody::Reasoning {
                    text,
                    elapsed_seconds: 0,
                }
            }
            StreamPart::Text => PartBody::Text { text },
        };
        let part = Part::new(body);
        self.current = Some((part.id, kind));
        changes.push(PartChange::Put(Box::new(part)));
    }
    fn end_stream_thought(&mut self, changes: &mut Vec<PartChange>) {
        if let (Some(started), Some((part_id, StreamPart::Reasoning))) =
            (self.thought_started_at.take(), self.current)
        {
            changes.push(PartChange::FinishReasoning {
                part_id,
                elapsed_seconds: started.elapsed().as_secs(),
            });
        }
    }
    async fn complete(
        &mut self,
        events: Option<&Events>,
        base_usage: Usage,
    ) -> Result<(), AshError> {
        let mut changes = Vec::new();
        self.end_stream_thought(&mut changes);
        self.publish(events, changes, base_usage).await?;
        if let Some(events) = events {
            self.content = events.inspect().await?;
        }
        Ok(())
    }
    fn finish(mut self, end: ResponseEnd) -> ModelResponse {
        let stats = self.stats();
        match end {
            ResponseEnd::Cancelled => ModelResponse::Cancelled { stats },
            ResponseEnd::Failed(error) => ModelResponse::Failed { error, stats },
            ResponseEnd::Stopped(reason) => ModelResponse::Stopped {
                content: self.content,
                reason,
                stats,
                observation: self.observation,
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
            input_tokens: self.observation.input_tokens.unwrap_or(0),
            output_tokens: self.observation.output_tokens.unwrap_or(0),
            generation_ms: elapsed_generation_ms(self.first_output_at),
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
        ModelResponse::Failed {
            error: AshError::Protocol(error),
            ..
        } => retryable(error),
        ModelResponse::Failed { .. } => false,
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
    parts.iter().any(|part| {
        matches!(&part.body,
            PartBody::Tool {
                progress: ToolProgress::Finished { result: Ok(output), .. },
                ..
            } if output.control == ash_core::LoopControl::Yield
        )
    })
}

fn retry_delay(attempt: u32) -> Duration {
    (RETRY_BASE * (1 << attempt)).min(RETRY_MAX)
}

pub(super) fn limit_tool_result(
    result: Result<ToolOutput, ToolError>,
) -> Result<ToolOutput, ToolError> {
    match result {
        Ok(mut output) => {
            limit_tool_text(&mut output);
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
    let mut output = ToolOutput::from(output);
    limit_tool_text(&mut output);
    output.text
}

fn limit_tool_text(output: &mut ToolOutput) {
    let total_bytes = output.text.len()
        + output
            .attachments
            .iter()
            .filter_map(|content| match content {
                ash_core::Content::Text(text) => Some(text.len()),
                ash_core::Content::Image { .. } => None,
            })
            .sum::<usize>();
    if total_bytes <= MAX_AGENT_OUTPUT_BYTES {
        return;
    }
    let head_bytes =
        MAX_AGENT_OUTPUT_BYTES - AGENT_OUTPUT_TRUNCATION_NOTICE.len() - AGENT_OUTPUT_TAIL_BYTES;
    let tail_offset = total_bytes - AGENT_OUTPUT_TAIL_BYTES;
    let mut notice = Some(AGENT_OUTPUT_TRUNCATION_NOTICE);
    let mut offset = 0;
    // Keep global text windows without moving images or concatenating the original blocks.
    for text in std::iter::once(&mut output.text).chain(output.attachments.iter_mut().filter_map(
        |content| match content {
            ash_core::Content::Text(text) => Some(text),
            ash_core::Content::Image { .. } => None,
        },
    )) {
        let mut head_end = head_bytes.saturating_sub(offset).min(text.len());
        let mut tail_start = tail_offset.saturating_sub(offset).min(text.len());
        offset += text.len();
        while !text.is_char_boundary(head_end) {
            head_end -= 1;
        }
        while !text.is_char_boundary(tail_start) {
            tail_start += 1;
        }
        if head_end < tail_start {
            *text = format!(
                "{}{}{}",
                &text[..head_end],
                notice.take().unwrap_or_default(),
                &text[tail_start..]
            );
        }
    }
}

#[cfg(test)]
mod tests {
    mod attempts;
    mod budget;
    mod definition;
    mod handoff;
    mod manual_compaction;

    enum TestEvent {
        Tail { parts: Vec<Part>, usage: Usage },
        Tool,
        Commit(TestCommit),
    }
    struct TestCommit {
        parts: Vec<Part>,
        usage: Usage,
        reply: oneshot::Sender<Result<Arc<[Part]>, AshError>>,
    }
    #[derive(Default)]
    struct ConfirmedParts {
        parts: Vec<Part>,
        usage: Usage,
    }
    impl ConfirmedParts {
        fn confirm(&mut self, request: TestCommit) {
            assert!(request.usage.covers(self.usage));
            let mut ids: HashSet<_> = self.parts.iter().map(|part| part.id).collect();
            for part in &request.parts {
                assert!(part.is_confirmable(), "unconfirmable part: {part:?}");
                assert!(ids.insert(part.id), "duplicate part: {}", part.id);
            }
            self.parts.extend(request.parts.iter().cloned());
            self.usage = request.usage;
            request.reply.send(Ok(request.parts.into())).unwrap();
        }
    }
    struct TestReceiver {
        receiver: Receiver,
        parts: Vec<Part>,
        staged: Option<Arc<[Part]>>,
    }
    fn test_channel(capacity: usize) -> (Sender, TestReceiver) {
        let (sender, receiver) = channel(capacity);
        (
            sender,
            TestReceiver {
                receiver,
                parts: Vec::new(),
                staged: None,
            },
        )
    }
    impl TestReceiver {
        fn handle(&mut self, event: EngineEvent) -> Option<TestEvent> {
            match event {
                EngineEvent::AcceptInput { reply, .. } => {
                    let _ = reply.send(Ok(()));
                    None
                }
                EngineEvent::Inbox { .. } | EngineEvent::CloseInbox { .. } => {
                    panic!("standalone runner has no inbox")
                }
                EngineEvent::Stage { parts, .. } => {
                    self.staged = Some(parts);
                    None
                }
                EngineEvent::Inspect { reply, .. } => {
                    let _ = reply.send(Ok(self.parts.clone()));
                    None
                }
                EngineEvent::Commit(request) => {
                    let parts = self
                        .staged
                        .take()
                        .expect("stage precedes identity confirmation");
                    assert!(parts.iter().map(|part| part.id).eq(request.part_ids));
                    self.parts.clear();
                    Some(TestEvent::Commit(TestCommit {
                        parts: parts.to_vec(),
                        usage: request.usage,
                        reply: request.reply,
                    }))
                }
                EngineEvent::Tool { part, .. } => {
                    self.put(*part);
                    Some(TestEvent::Tool)
                }
                EngineEvent::Change { changes, usage, .. } => {
                    for change in changes {
                        match change {
                            PartChange::Clear => self.parts.clear(),
                            PartChange::Put(part) => self.put(*part),
                            PartChange::Append { part_id, text } => match &mut self
                                .parts
                                .iter_mut()
                                .find(|part| part.id == part_id)
                                .unwrap()
                                .body
                            {
                                PartBody::Text { text: body }
                                | PartBody::Reasoning { text: body, .. } => body.push_str(&text),
                                _ => panic!("invalid append"),
                            },
                            PartChange::FinishReasoning {
                                part_id,
                                elapsed_seconds,
                            } => match &mut self
                                .parts
                                .iter_mut()
                                .find(|part| part.id == part_id)
                                .unwrap()
                                .body
                            {
                                PartBody::Reasoning {
                                    elapsed_seconds: elapsed,
                                    ..
                                } => *elapsed = elapsed_seconds,
                                _ => panic!("invalid reasoning completion"),
                            },
                        }
                    }
                    Some(TestEvent::Tail {
                        parts: self.parts.clone(),
                        usage,
                    })
                }
            }
        }
        fn put(&mut self, part: Part) {
            if let Some(old) = self.parts.iter_mut().find(|old| old.id == part.id) {
                *old = part;
            } else {
                self.parts.push(part);
            }
        }
        async fn recv(&mut self) -> Option<TestEvent> {
            loop {
                let event = self.receiver.recv().await?;
                if let Some(event) = self.handle(event) {
                    return Some(event);
                }
            }
        }
        fn try_recv(&mut self) -> Result<TestEvent, mpsc::error::TryRecvError> {
            loop {
                let event = self.receiver.try_recv()?;
                if let Some(event) = self.handle(event) {
                    return Ok(event);
                }
            }
        }
    }

    use super::*;
    use std::{
        collections::VecDeque,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Mutex,
        },
    };

    #[test]
    fn retains_plain_text_and_error_head_tail_truncation() {
        let text = format!("head{}tail", "x".repeat(100 * 1024));
        let head_bytes =
            MAX_AGENT_OUTPUT_BYTES - AGENT_OUTPUT_TRUNCATION_NOTICE.len() - AGENT_OUTPUT_TAIL_BYTES;
        let expected = format!(
            "head{}{AGENT_OUTPUT_TRUNCATION_NOTICE}{}tail",
            "x".repeat(head_bytes - 4),
            "x".repeat(AGENT_OUTPUT_TAIL_BYTES - 4)
        );
        assert_eq!(
            limit_tool_result(Ok(ToolOutput::from(text.clone())))
                .unwrap()
                .text,
            expected
        );
        let error = limit_tool_result(Err(ToolError::Execution(text.clone()))).unwrap_err();
        assert!(matches!(error, ToolError::Execution(output) if output == expected));
        let error = limit_tool_result(Err(ToolError::CommandFailed {
            status: "7".into(),
            output: text,
        }))
        .unwrap_err();
        assert!(matches!(error, ToolError::CommandFailed { status, output }
            if status == "7" && output == expected));
    }

    #[test]
    fn limits_text_after_images_without_losing_the_image() {
        for bytes in [100 * 1024, 9 * 1024 * 1024] {
            let image = ash_core::Content::Image {
                media_type: "image/png".into(),
                data: vec![1, 2, 3].into(),
            };
            let text = format!("head{}tail", "x".repeat(bytes));
            let expected = limit_tool_output(text.clone());
            let output = limit_tool_result(Ok(ToolOutput::with_attachments(
                "",
                vec![image.clone(), ash_core::Content::Text(text)],
            )))
            .unwrap();
            assert_eq!(
                output.attachments,
                vec![image, ash_core::Content::Text(expected)]
            );
        }
    }

    #[test]
    fn shares_head_and_tail_budget_across_text_blocks_in_original_order() {
        let image = ash_core::Content::Image {
            media_type: "image/png".into(),
            data: vec![1, 2, 3].into(),
        };
        let head = "a".repeat(40 * 1024);
        let output = limit_tool_result(Ok(ToolOutput::with_attachments(
            head.clone(),
            vec![
                image.clone(),
                ash_core::Content::Text("b".repeat(20 * 1024)),
                image.clone(),
                ash_core::Content::Text("c".repeat(30 * 1024)),
                ash_core::Content::Text("d".repeat(30 * 1024)),
            ],
        )))
        .unwrap();
        let remaining_head = MAX_AGENT_OUTPUT_BYTES
            - AGENT_OUTPUT_TRUNCATION_NOTICE.len()
            - AGENT_OUTPUT_TAIL_BYTES
            - head.len();
        assert_eq!(output.text, head);
        assert_eq!(
            output.attachments,
            vec![
                image.clone(),
                ash_core::Content::Text(format!(
                    "{}{AGENT_OUTPUT_TRUNCATION_NOTICE}",
                    "b".repeat(remaining_head)
                )),
                image,
                ash_core::Content::Text(String::new()),
                ash_core::Content::Text("d".repeat(AGENT_OUTPUT_TAIL_BYTES)),
            ]
        );
        assert_eq!(
            output
                .model_input()
                .content
                .iter()
                .filter_map(|block| match block {
                    ash_core::Content::Text(text) => Some(text.len()),
                    ash_core::Content::Image { .. } => None,
                })
                .sum::<usize>(),
            MAX_AGENT_OUTPUT_BYTES
        );
    }

    #[test]
    fn preserves_small_text_blocks_and_images() {
        let output = ToolOutput::with_attachments(
            "before",
            vec![
                ash_core::Content::Image {
                    media_type: "image/png".into(),
                    data: vec![1, 2, 3].into(),
                },
                ash_core::Content::Text("after".into()),
            ],
        );
        assert_eq!(limit_tool_result(Ok(output.clone())).unwrap(), output);
    }

    #[test]
    fn aligns_shared_head_and_tail_boundaries_to_utf8() {
        let output = limit_tool_result(Ok(ToolOutput::with_attachments(
            "🦀".repeat(15 * 1024),
            vec![ash_core::Content::Text("尾".repeat(10 * 1024))],
        )))
        .unwrap();
        let text = output.model_input().into_text();
        // Input's separator is not part of the tool's text budget.
        assert!(
            output.text.len()
                + match &output.attachments[0] {
                    ash_core::Content::Text(text) => text.len(),
                    _ => unreachable!(),
                }
                <= MAX_AGENT_OUTPUT_BYTES
        );
        assert_eq!(text.matches(AGENT_OUTPUT_TRUNCATION_NOTICE).count(), 1);
        assert!(text.starts_with("🦀"));
        assert!(text.ends_with("尾"));
    }

    #[tokio::test]
    async fn publishes_thought_elapsed_before_completion() {
        let (sender, mut receiver) = test_channel(4);
        let events = Events::new(MessageId::new(), "test/model".into(), sender);
        let capabilities = Capabilities::new(&Agent::new(ash_core::ModelId::new("test"), vec![]));
        let mut response = ResponseAccumulator::new(&capabilities);
        response
            .update(
                Some(&events),
                ModelEvent::Reasoning("first".into()),
                Usage::default(),
            )
            .await
            .unwrap();
        receiver.recv().await.unwrap();
        response.thought_started_at = Some(Instant::now() - Duration::from_secs(2));
        response
            .update(
                Some(&events),
                ModelEvent::Reasoning(" second".into()),
                Usage::default(),
            )
            .await
            .unwrap();
        let TestEvent::Tail { parts, .. } = receiver.recv().await.unwrap() else {
            panic!("expected streamed parts");
        };
        assert!(
            matches!(&parts[0].body, PartBody::Reasoning { text, .. } if text == "first second")
        );
        assert!(response.thought_started_at.is_some());
    }

    #[tokio::test]
    async fn freezes_thought_elapsed_when_text_starts() {
        let capabilities = Capabilities::new(&Agent::new(ash_core::ModelId::new("test"), vec![]));
        let mut response = ResponseAccumulator::new(&capabilities);
        response
            .update(
                None,
                ModelEvent::Reasoning("thought".into()),
                Usage::default(),
            )
            .await
            .unwrap();
        response.thought_started_at = Some(Instant::now() - Duration::from_secs(3));
        response
            .update(None, ModelEvent::Text("answer".into()), Usage::default())
            .await
            .unwrap();
        let thought = response.content[0].clone();
        response
            .update(
                None,
                ModelEvent::Usage(ModelUsage {
                    input_tokens: Some(0),
                    output_tokens: Some(0),
                    complete: true,
                    ..Default::default()
                }),
                Usage::default(),
            )
            .await
            .unwrap();
        assert_eq!(response.content[0], thought);
        assert!(response.thought_started_at.is_none());
        assert!(
            matches!(thought.body, PartBody::Reasoning { elapsed_seconds, .. } if elapsed_seconds >= 3)
        );
    }

    #[tokio::test]
    async fn starts_thought_timer_after_private_continuation() {
        let capabilities = Capabilities::new(&Agent::new(ash_core::ModelId::new("test"), vec![]));
        let mut response = ResponseAccumulator::new(&capabilities);
        response
            .update(
                None,
                ModelEvent::Continuation(ash_core::Continuation {
                    tools_hash: None,
                    protocol: "test".into(),
                    model: "model".into(),
                    data: serde_json::json!({"private": "opaque"}),
                }),
                Usage::default(),
            )
            .await
            .unwrap();
        response
            .update(
                None,
                ModelEvent::Reasoning("visible".into()),
                Usage::default(),
            )
            .await
            .unwrap();
        assert_eq!(response.content.len(), 2);
        assert!(response.content[0].provider.is_some());
        assert!(response.content[1].provider.is_none());
        assert!(response.thought_started_at.is_some());
    }

    #[tokio::test]
    async fn publishes_tool_names_and_parameter_previews_together() {
        let tool = ash_core::define_tool_with_options(
            "read",
            "read a file",
            ash_core::ToolOptions {
                preview: |input| ash_core::ToolPreview {
                    description: input["path"].as_str().unwrap().into(),
                    resource: Some(ash_core::ToolResource::File {
                        path: input["path"].as_str().unwrap().into(),
                        line: None,
                        limit: None,
                        read: true,
                    }),
                    ..Default::default()
                },
                ..Default::default()
            },
            |_, _: serde_json::Value| async { Ok::<_, ToolError>("unused") },
        )
        .unwrap();
        let capabilities =
            Capabilities::new(&Agent::new(ash_core::ModelId::new("test"), vec![tool]));
        let (sender, mut receiver) = channel(8);
        let events = Events::new(MessageId::new(), "test".into(), sender);
        let mut response = ResponseAccumulator::new(&capabilities);
        let long_path = "x".repeat(5000);
        for (name, path) in [
            ("read", "a.rs"),
            ("read", "b.rs"),
            ("remote", "c.rs"),
            ("read", long_path.as_str()),
        ] {
            let input = serde_json::json!({"path": path});
            let arguments = input.to_string();
            response
                .update(
                    Some(&events),
                    ModelEvent::ToolCall {
                        id: ash_core::ToolCallId::new(),
                        name: name.into(),
                        arguments: arguments.clone(),
                    },
                    Usage::default(),
                )
                .await
                .unwrap();
            let EngineEvent::Change { changes, .. } = receiver.try_recv().unwrap() else {
                panic!("expected a tool publication before the response ends");
            };
            let [PartChange::Put(part)] = changes.as_slice() else {
                panic!("the whole tool must be published in one change");
            };
            let PartBody::Tool {
                name: published_name,
                preview,
                progress: ToolProgress::Preparing { input_text },
                ..
            } = &part.body
            else {
                panic!("expected a tool waiting for execution");
            };
            let expected = if name == "read" {
                capabilities
                    .selected_tools()
                    .next()
                    .unwrap()
                    .preview(&input)
            } else {
                ash_core::ToolPreview::generic(&input)
            };
            assert_eq!(published_name, name);
            assert_eq!(input_text, &arguments);
            assert_eq!(preview.as_ref(), &expected.bounded());
            assert!(receiver.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn applies_model_events_without_publication() {
        let capabilities = Capabilities::new(&Agent::new(ash_core::ModelId::new("test"), vec![]));
        let mut response = ResponseAccumulator::new(&capabilities);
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
            ModelEvent::Usage(ModelUsage {
                input_tokens: Some(12),
                output_tokens: Some(7),
                complete: true,
                ..Default::default()
            }),
            ModelEvent::Usage(ModelUsage {
                input_tokens: Some(5),
                output_tokens: Some(9),
                complete: true,
                ..Default::default()
            }),
            ModelEvent::Stop(StopReason::EndTurn),
        ] {
            response
                .update(None, event, Usage::default())
                .await
                .unwrap();
        }
        assert_eq!(response.content.len(), 4);
        assert!(matches!(&response.content[0].body,
            PartBody::Reasoning { text, .. } if text == "first thought"));
        assert!(matches!(&response.content[1].body,
            PartBody::Text { text } if text == "an answer"));
        assert!(matches!(&response.content[2].body,
            PartBody::Tool { call_id: id, name, preview, progress: ToolProgress::Preparing { input_text } }
            if id == &call_id && name == "effect" && input_text == "{\"value\":1}" && preview.description == "value: 1"));
        assert_eq!(
            response.content[3].provider,
            Some(ProviderData {
                route: "".into(),
                protocol: "test".into(),
                model: "model".into(),
                data: serde_json::json!({"private": "opaque"}),
                tools_hash: None,
            })
        );
        assert_eq!(response.stats().input_tokens, 5);
        assert_eq!(response.stats().output_tokens, 9);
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
            let tokens = if request.context.summary().is_some() {
                10
            } else if self.compact_after_output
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
    ) -> (Runner<'_>, TestReceiver) {
        let (sender, receiver) = test_channel(8);
        let id = MessageId::new();
        let state = State {
            capabilities: Capabilities::new(&agent),
            context,
            compaction: None,
        };
        (
            Runner {
                initial_accepted: false,
                initial_permit: None,
                confirmed_tail: None,
                response_boundaries: Vec::new(),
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
                stats: ModelCallStats::default(),
            },
            receiver,
        )
    }

    #[tokio::test]
    async fn final_response_closes_the_inbox_without_requesting_unread_reports() {
        let model = Scripted {
            responses: Mutex::new(VecDeque::from([vec![ModelEvent::Text(
                "final reply".into(),
            )]])),
            ..Default::default()
        };
        let context = ModelContext::default().with_current(Input::from("task"), vec![]);
        let (mut runner, mut receiver) = confirmation_runner(
            &model,
            Agent::new(ash_core::ModelId::new("test"), vec![]),
            context,
        );
        runner.events = runner.events.with_inbox();
        let serve = async {
            let mut reads = 0;
            loop {
                let event = receiver.receiver.recv().await.unwrap();
                match event {
                    EngineEvent::Inbox { reply, .. } => {
                        reads += 1;
                        assert_eq!(reads, 1, "a final response must not poll for late reports");
                        assert!(reply.send(Ok(None)).is_ok());
                    }
                    EngineEvent::CloseInbox { reply, .. } => {
                        assert_eq!(reads, 1);
                        reply.send(Ok(())).unwrap();
                        break;
                    }
                    event => {
                        if let Some(TestEvent::Commit(request)) = receiver.handle(event) {
                            request.reply.send(Ok(request.parts.into())).unwrap();
                        }
                    }
                }
            }
        };
        let (result, ()) = tokio::join!(runner.run_loop(), serve);
        assert_eq!(result.unwrap(), MessageResult::Stopped(StopReason::EndTurn));
        assert_eq!(model.requests.lock().unwrap().len(), 1);
    }

    fn skill_result(tools: Vec<String>) -> Part {
        Part::new(PartBody::Tool {
            preview: Default::default(),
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
                ash_core::define_tool("read", "read", |_, (): ()| async { Ok("read") }).unwrap(),
            ],
        )
        .configure(&crate::AgentConfig::new(
            ash_core::ModelId::new("test"),
            Some(
                crate::Profile::parse(
                    "editor",
                    "---\ndescription: Editor\ntools: edit\n---\nEdit files",
                )
                .unwrap(),
            ),
            None,
        ))
        .unwrap()
    }

    #[tokio::test]
    async fn rejected_commit_preserves_context_and_capabilities() {
        let agent = restricted_agent();
        let model = Scripted::default();
        let (mut runner, mut receiver) = confirmation_runner(
            &model,
            agent,
            ModelContext::default().with_current(Input::user("input"), vec![]),
        );
        let original = runner.state.context.clone();
        let next = runner.state.clone();
        let reject = async {
            let TestEvent::Commit(request) = receiver.recv().await.unwrap() else {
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
        let records = changed_skill_catalog();
        let catalog = ash_core::EffectiveContext::from_iter(&records);
        runner
            .state
            .capabilities
            .refresh(&runner.agent, vec![], &catalog)
            .unwrap();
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
            assert_eq!(
                runner
                    .state
                    .capabilities
                    .selected_tools()
                    .next()
                    .unwrap()
                    .name(),
                "edit"
            );
        }
    }

    fn changed_skill_catalog() -> [ash_core::ContextRecord; 1] {
        [ash_core::ContextRecord::new(
            ash_core::ContextUpdate::SkillCatalog {
                entries: vec![ash_core::SkillEntry {
                    name: "review".into(),
                    description: "review".into(),
                    tools: vec!["read".into()],
                }],
            },
        )]
    }

    #[tokio::test]
    async fn confirmed_typed_skill_effects_are_revalidated_only_in_the_current_execution() {
        let agent = restricted_agent();
        let model = Scripted::default();
        let (mut runner, mut receiver) = confirmation_runner(
            &model,
            agent.clone(),
            ModelContext::default().with_current(Input::user("input"), vec![]),
        );
        let next = runner.state.clone();
        let accept = async {
            let TestEvent::Commit(request) = receiver.recv().await.unwrap() else {
                panic!("expected commit")
            };

            request
                .reply
                .send(Ok(request.parts.clone().into()))
                .unwrap();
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
            runner
                .state
                .capabilities
                .selected_tools()
                .next()
                .unwrap()
                .name(),
            "edit"
        );
        let records = changed_skill_catalog();
        let catalog = ash_core::EffectiveContext::from_iter(&records);
        let error = runner
            .state
            .capabilities
            .refresh(&agent, vec![], &catalog)
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("does not allow skill to enable tool: read"));
        let mut another_execution = Capabilities::new(&agent);
        another_execution.refresh(&agent, vec![], &catalog).unwrap();
    }

    #[test]
    fn catalog_budget_validates_effective_values_instead_of_accumulating_history() {
        let agent = Agent::new(ash_core::ModelId::new("test"), vec![]);
        let catalogs = ["old", "new"].map(|name| {
            Arc::new(ash_core::ModelItem::Context(
                ash_core::ContextUpdate::SkillCatalog {
                    entries: vec![ash_core::SkillEntry {
                        name: name.into(),
                        description: "x".repeat(40 * 1024),
                        tools: vec![],
                    }],
                }
                .into(),
            ))
        });
        let state = State {
            capabilities: Capabilities::new(&agent),
            context: ModelContext::default().with_current(Input::user("input"), catalogs.to_vec()),
            compaction: None,
        };
        state.validate().unwrap();
        assert_eq!(state.context.current().unwrap().1.len(), 2);
    }

    fn compaction_runner(model: &dyn ModelClient) -> (Runner<'_>, TestReceiver) {
        let agent = Agent::new(ash_core::ModelId::new("test"), vec![]);
        let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
        prefix.push(Input::user("history"), vec![]);
        let (mut runner, receiver) = confirmation_runner(
            model,
            agent,
            prefix.clone().with_current(Input::user("current"), vec![]),
        );
        runner.state.compaction = Some(Arc::new(CompactionPlan {
            covered: ash_core::TurnCursor::EndOfTurn {
                turn_id: uuid::Uuid::from(MessageId::new()).into(),
            },
            execution: false,
            prefix,
        }));
        (runner, receiver)
    }

    fn instruction_update(body: &str) -> ash_core::ContextRecord {
        ash_core::ContextUpdate::Instructions {
            files: vec![ash_core::InstructionFile {
                path: "AGENTS.md".into(),
                body: body.into(),
            }],
        }
        .into()
    }

    #[tokio::test]
    async fn chronological_update_preserves_confirmed_baseline() {
        let model = Scripted::default();
        let initial = instruction_update("initial");
        let update = instruction_update("later");
        let context = ModelContext::default()
            .with_baseline(
                vec![initial.clone()],
                ash_core::render_system(std::slice::from_ref(&initial)),
            )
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
            let TestEvent::Commit(request) = receiver.recv().await.unwrap() else {
                panic!("expected commit")
            };
            assert!(
                matches!(request.parts.as_slice(), [Part { body: PartBody::Context { update: value }, .. }] if value == &update)
            );

            request
                .reply
                .send(Ok(request.parts.clone().into()))
                .unwrap();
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
            let mut prefix = ModelContext::default().with_baseline(
                vec![initial.clone()],
                ash_core::render_system(std::slice::from_ref(&initial)),
            );
            prefix.push(
                Input::user("old"),
                vec![Arc::new(ash_core::ModelItem::Context(covered.clone()))],
            );
            let mut context = prefix.clone();
            context.push(
                Input::user("retained"),
                vec![
                    Arc::new(ash_core::ModelItem::Context(latest.clone())),
                    Arc::new(ash_core::ModelItem::Text("keep".into())),
                ],
            );
            context = context.with_current(Input::user("current"), vec![]);
            let model = CompactionModel(completion);
            let (mut runner, mut receiver) = confirmation_runner(
                &model,
                Agent::new(ash_core::ModelId::new("test"), vec![]),
                context.clone(),
            );
            runner.state.compaction = Some(Arc::new(CompactionPlan {
                covered: ash_core::TurnCursor::EndOfTurn {
                    turn_id: uuid::Uuid::from(MessageId::new()).into(),
                },
                execution: false,
                prefix,
            }));
            if matches!(completion, Completion::Cancel) {
                runner.cancellation.cancel();
            }
            let accept = async {
                loop {
                    if let TestEvent::Commit(request) = receiver.recv().await.unwrap() {
                        match completion {
                            Completion::Success => assert!(matches!(request.parts.as_slice(),
                                [Part { body: PartBody::Summary { progress: SummaryProgress::Finished { .. } }, .. },
                                 Part { body: PartBody::ContextBaseline { values, .. }, .. }] if values == &vec![latest.clone()])),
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

                        request
                            .reply
                            .send(Ok(request.parts.clone().into()))
                            .unwrap();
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
                    |item| matches!(item.as_ref(), ash_core::ModelItem::Text(text) if text == "keep")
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
    async fn manual_compaction_failure_preserves_extension_continuations_without_current_exchange()
    {
        struct FailedSummary;
        impl ModelClient for FailedSummary {
            fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
                Err(ProtocolError::InvalidResponse("summary failed".into()))
            }
        }

        let extension_tool =
            ash_core::define_tool("extension_tool", "extension tool", |_, (): ()| async {
                Ok("done")
            })
            .unwrap();
        let historical_hash = tools_hash(&[extension_tool.definition()]).unwrap();
        let agent = Agent::new(ash_core::ModelId::new("test"), vec![]);
        assert_ne!(
            historical_hash,
            tools_hash(&Capabilities::new(&agent).definitions()).unwrap()
        );
        let mut context = ModelContext::default().with_baseline(vec![], "frozen system".into());
        context.push(
            Input::user("history"),
            vec![
                Arc::new(ash_core::ModelItem::Text("previous answer".into())),
                Arc::new(ash_core::ModelItem::Continuation(ash_core::Continuation {
                    tools_hash: Some(historical_hash),
                    protocol: "anthropic".into(),
                    model: "test".into(),
                    data: serde_json::json!({"signature": "extension continuation"}),
                })),
            ],
        );
        assert!(context.current().is_none());
        let model = FailedSummary;
        let (mut runner, mut receiver) = confirmation_runner(&model, agent, context.clone());
        let plan = Arc::new(CompactionPlan {
            covered: ash_core::TurnCursor::EndOfTurn {
                turn_id: uuid::Uuid::from(MessageId::new()).into(),
            },
            execution: false,
            prefix: context.clone(),
        });
        runner.state.compaction = Some(plan.clone());
        let accept = async {
            loop {
                if let TestEvent::Commit(request) = receiver.recv().await.unwrap() {
                    assert!(matches!(
                        request.parts.as_slice(),
                        [Part {
                            body: PartBody::Summary {
                                progress: SummaryProgress::Failed { error, .. }
                            },
                            ..
                        }] if error == "protocol: invalid upstream response: summary failed"
                    ));
                    request.reply.send(Ok(request.parts.into())).unwrap();
                    break;
                }
            }
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(runner.compact(), accept)
        })
        .await
        .expect("failed manual compaction must confirm its summary without requiring a current exchange");
        assert!(matches!(
            result,
            Err(AshError::Protocol(ProtocolError::InvalidResponse(error))) if error == "summary failed"
        ));
        assert_eq!(runner.state.context, context);
        assert!(Arc::ptr_eq(
            runner.state.compaction.as_ref().unwrap(),
            &plan
        ));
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
                if let TestEvent::Commit(request) = receiver.recv().await.unwrap() {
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
        runner.state.compaction = Some(Arc::new(CompactionPlan {
            covered: ash_core::TurnCursor::EndOfTurn {
                turn_id: uuid::Uuid::from(MessageId::new()).into(),
            },
            execution: false,
            prefix: invalid_prefix,
        }));
        let accept = async {
            loop {
                if let TestEvent::Commit(request) = receiver.recv().await.unwrap() {
                    assert!(matches!(
                        request.parts[0].body,
                        PartBody::Summary {
                            progress: SummaryProgress::Failed { .. }
                        }
                    ));

                    request
                        .reply
                        .send(Ok(request.parts.clone().into()))
                        .unwrap();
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
        context: ExecutionContext,
        output: ToolOutput,
        effects: Arc<AtomicUsize>,
    ) -> (ExecutionOutcome, Vec<Part>) {
        let session = SessionId::new();
        let id = MessageId::new();
        let mut confirmed = ConfirmedParts::default();
        let tool = ash_core::define_tool("effect", "effect", move |_, _: serde_json::Value| {
            let output = output.clone();
            effects.fetch_add(1, Ordering::SeqCst);
            async move { Ok::<_, ToolError>(output) }
        })
        .unwrap();
        let (sender, mut receiver) = test_channel(64);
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
            if let TestEvent::Commit(request) = event {
                confirmed.confirm(request);
            }
        }
        (task.await.unwrap(), confirmed.parts)
    }
    #[tokio::test]
    async fn streaming_part_boundaries_bypass_the_content_throttle() {
        let (sender, mut receiver) = test_channel(8);
        let events = Events::new(MessageId::new(), "test".into(), sender);
        let capabilities = Capabilities::new(&Agent::new(ash_core::ModelId::new("test"), vec![]));
        let mut accumulator = ResponseAccumulator::new(&capabilities);
        let mut previous = None;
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
            accumulator
                .update(Some(&events), event, Usage::default())
                .await
                .unwrap();
            let TestEvent::Tail { parts, .. } =
                receiver.try_recv().expect("new Part publishes immediately")
            else {
                panic!("expected a streaming tail");
            };
            let part = parts.last().unwrap();
            assert_ne!(
                Some(part.id),
                previous,
                "each boundary publishes a new Part"
            );
            previous = Some(part.id);
        }
        accumulator
            .update(
                Some(&events),
                ModelEvent::Text("next".into()),
                Usage::default(),
            )
            .await
            .unwrap();
        receiver
            .try_recv()
            .expect("switching from a tool to text publishes immediately");
        accumulator
            .update(
                Some(&events),
                ModelEvent::Text(" delta".into()),
                Usage::default(),
            )
            .await
            .unwrap();
        assert!(
            receiver.try_recv().is_ok(),
            "every domain delta reaches the single Runtime publisher"
        );
    }

    #[tokio::test]
    async fn streaming_tail_includes_cumulative_usage() {
        let (sender, mut receiver) = test_channel(2);
        let events = Events::new(MessageId::new(), "test".into(), sender);
        let base = Usage {
            input_tokens: 5,
            output_tokens: 2,
            generation_ms: 10,
        };
        let capabilities = Capabilities::new(&Agent::new(ash_core::ModelId::new("test"), vec![]));
        let mut accumulator = ResponseAccumulator::new(&capabilities);
        accumulator
            .update(Some(&events), ModelEvent::Text("streaming".into()), base)
            .await
            .unwrap();
        receiver.recv().await.unwrap();
        accumulator
            .update(
                Some(&events),
                ModelEvent::Usage(ModelUsage {
                    input_tokens: Some(12),
                    output_tokens: Some(7),
                    complete: true,
                    ..Default::default()
                }),
                base,
            )
            .await
            .unwrap();
        let TestEvent::Tail { usage, .. } =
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
                    Ok(ModelEvent::Usage(ModelUsage {
                        input_tokens: Some(input_tokens),
                        output_tokens: Some(output_tokens),
                        complete: true,
                        ..Default::default()
                    })),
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
            ExecutionContext {
                model: ModelContext::default()
                    .with_baseline(vec![], String::new())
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
        assert_eq!(parts.len(), 2);
        assert!(matches!(&parts[0].body, PartBody::Text { text } if text == "confirmed"));
        assert!(matches!(parts[1].body, PartBody::ResponseEnd { .. }));
    }
    struct Budgeted {
        preparations: AtomicUsize,
        streams: AtomicUsize,
        tokens: usize,
        compaction_tokens: Option<usize>,
        continuation_tokens: Option<usize>,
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
            } else if request.context.summary().is_some() {
                self.continuation_tokens.unwrap_or(self.tokens)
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
                continuation_tokens: Some(20),
                retry: true,
            });
            let (outcome, _) = recorded_execution(
                model.clone(),
                ExecutionContext {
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
                let tokens = if request.context.summary().is_some() {
                    20
                } else {
                    85
                };
                Ok(PreparedModelRequest::new(Some(tokens), move || {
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
                let (sender, mut receiver) = test_channel(8);
                let id = MessageId::new();
                let mut confirmed = ConfirmedParts::default();
                let cancellation = CancellationToken::new();
                let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
                prefix.push(Input::user("old input"), Vec::new());
                let task = tokio::spawn(run(
                    Arc::new(SummaryModel(completion)),
                    Agent::new(ash_core::ModelId::new("test"), vec![]).with_max_context_tokens(100),
                    ExecutionContext {
                        model: prefix
                            .clone()
                            .with_current(Input::user("current"), Vec::new()),
                        compaction: Some(CompactionPlan {
                            covered: ash_core::TurnCursor::EndOfTurn {
                                turn_id: uuid::Uuid::from(MessageId::new()).into(),
                            },
                            execution: false,
                            prefix,
                        }),
                    },
                    Execution {
                        session_id: SessionId::new(),
                        kind,
                        committer: Committer::new(id, sender.clone()),
                        events: Events::new(id, "test".into(), sender),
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
                        TestEvent::Tail { parts, .. } => {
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
                        TestEvent::Commit(request) => confirmed.confirm(request),
                        TestEvent::Tool => panic!("compaction never invokes a tool"),
                    }
                }
                let outcome = task.await.unwrap();
                let part = confirmed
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
            continuation_tokens: Some(20),
            retry: false,
        });
        let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
        prefix.push(Input::user("old"), Vec::new());
        let (outcome, parts) = recorded_execution(
            model.clone(),
            ExecutionContext {
                model: prefix
                    .clone()
                    .with_current(Input::user("current"), Vec::new()),
                compaction: Some(CompactionPlan {
                    covered: ash_core::TurnCursor::EndOfTurn {
                        turn_id: uuid::Uuid::from(MessageId::new()).into(),
                    },
                    execution: false,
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
            continuation_tokens: Some(20),
            retry: false,
        });
        let id = MessageId::new();
        let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
        prefix.push(Input::user("old"), Vec::new());
        let (sender, mut receiver) = test_channel(8);
        let task = tokio::spawn(run(
            model.clone(),
            Agent::new(ash_core::ModelId::new("test"), vec![]).with_max_context_tokens(100),
            ExecutionContext {
                model: prefix
                    .clone()
                    .with_current(Input::user("current"), Vec::new()),
                compaction: Some(CompactionPlan {
                    covered: ash_core::TurnCursor::EndOfTurn {
                        turn_id: uuid::Uuid::from(MessageId::new()).into(),
                    },
                    execution: false,
                    prefix,
                }),
            },
            Execution {
                session_id: SessionId::new(),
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
            if let TestEvent::Commit(request) = event {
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
            continuation_tokens: Some(20),
            retry: false,
        });
        let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
        prefix.push(Input::user("old"), Vec::new());
        let (outcome, _) = recorded_execution(
            model.clone(),
            ExecutionContext {
                model: prefix
                    .clone()
                    .with_current(Input::user("current"), Vec::new()),
                compaction: Some(CompactionPlan {
                    covered: ash_core::TurnCursor::EndOfTurn {
                        turn_id: uuid::Uuid::from(MessageId::new()).into(),
                    },
                    execution: false,
                    prefix,
                }),
            },
            "unused".into(),
            Arc::new(AtomicUsize::new(0)),
        )
        .await;
        assert_eq!(
            outcome.result,
            MessageResult::Failed(
                AshError::from(compaction::CompactionError::InputLimit {
                    tokens: 101,
                    budget: 100
                })
                .to_string(),
            )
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
            continuation_tokens: Some(101),
            retry: false,
        });
        let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
        prefix.push(Input::user("old"), Vec::new());
        let (outcome, parts) = recorded_execution(
            model,
            ExecutionContext {
                model: prefix
                    .clone()
                    .with_current(Input::user("current"), Vec::new()),
                compaction: Some(CompactionPlan {
                    covered: ash_core::TurnCursor::EndOfTurn {
                        turn_id: uuid::Uuid::from(MessageId::new()).into(),
                    },
                    execution: false,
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
        let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
        prefix.push(
            Input::user("old"),
            vec![Arc::new(ash_core::ModelItem::Text("answer".into()))],
        );
        let mut context = prefix.clone();
        context.push(
            Input::user("retained"),
            vec![Arc::new(ash_core::ModelItem::Text(
                "retained answer".into(),
            ))],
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
            ExecutionContext {
                model: context,
                compaction: Some(CompactionPlan {
                    covered: ash_core::TurnCursor::EndOfTurn {
                        turn_id: uuid::Uuid::from(MessageId::new()).into(),
                    },
                    execution: false,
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
        assert!(items.iter().any(|item| matches!(item.as_ref(), ash_core::ModelItem::Thought { text, .. } if text == "thought")));
        assert!(items.iter().any(
            |item| matches!(item.as_ref(), ash_core::ModelItem::Text(text) if text == "working")
        ));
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
            .any(|item| matches!(item.as_ref(), ash_core::ModelItem::Continuation(_))));
    }
    #[tokio::test]
    async fn inbox_compacts_confirmed_content_before_accepting_a_batch_over_the_byte_budget() {
        let model = Scripted {
            responses: Mutex::new(VecDeque::from([vec![ModelEvent::Text("summary".into())]])),
            ..Default::default()
        };
        let tail = Part::text("confirmed");
        let context = ModelContext::default()
            .with_baseline(vec![], String::new())
            .with_current(
                Input::from("initial"),
                vec![Arc::new(ash_core::ModelItem::Text(
                    "x".repeat(6 * 1024 * 1024),
                ))],
            );
        let (mut runner, mut receiver) = confirmation_runner(
            &model,
            Agent::new(ash_core::ModelId::new("test"), vec![]),
            context,
        );
        runner.confirmed_tail = Some(tail.id);
        runner.events = runner.events.with_inbox();
        let input = Arc::new(Input::from(format!(
            "pending input {}",
            "y".repeat(3 * 1024 * 1024)
        )));
        let receipt_id = PartId::new();
        let input_id = MessageId::new();
        let serve = async {
            let EngineEvent::Inbox { reply, .. } = receiver.receiver.recv().await.unwrap() else {
                panic!("expected inbox request");
            };
            assert!(reply
                .send(Ok(Some(InputBatch {
                    part_id: receipt_id,
                    inputs: vec![InboxInput {
                        id: input_id,
                        content: input.clone()
                    }],
                })))
                .is_ok());
            let mut batches = Vec::new();
            while batches.len() < 2 {
                if let TestEvent::Commit(request) = receiver.recv().await.unwrap() {
                    batches.push(request.parts.clone());
                    request.reply.send(Ok(request.parts.into())).unwrap();
                }
            }
            batches
        };
        let (received, batches) = tokio::join!(runner.receive(), serve);
        assert!(received.unwrap().is_some());
        assert!(
            matches!(&batches[0][0].body, PartBody::Summary { progress: SummaryProgress::Finished { covered_part: Some(id), .. } } if *id == tail.id)
        );
        assert_eq!(batches[1][0].id, receipt_id);
        assert!(
            matches!(&batches[1][0].body, PartBody::Received { input_ids } if input_ids == &[input_id])
        );
        assert_eq!(runner.state.context.summary(), Some("summary"));
        assert!(
            matches!(runner.state.context.current().unwrap().1, [item] if matches!(item.as_ref(), ash_core::ModelItem::Input(value) if value.as_ref() == input.as_ref()))
        );
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(!requests[0]
            .context
            .current()
            .unwrap()
            .0
            .text()
            .contains("pending input"));
    }

    #[tokio::test]
    async fn automatic_compaction_can_cover_a_confirmed_prefix_of_the_current_execution() {
        let model = Arc::new(Scripted {
            responses: Mutex::new(VecDeque::from([
                vec![ModelEvent::Text("working".into()), tool_event()],
                vec![ModelEvent::Text("summary".into())],
                vec![ModelEvent::Text("done".into())],
            ])),
            requests: Mutex::new(Vec::new()),
            compact_after_output: true,
        });
        let (outcome, parts) = recorded_execution(
            model.clone(),
            ExecutionContext {
                model: ModelContext::default()
                    .with_baseline(vec![], String::new())
                    .with_current(Input::user("current"), vec![]),
                compaction: None,
            },
            "tool result".into(),
            Arc::new(AtomicUsize::new(0)),
        )
        .await;
        assert_eq!(outcome.result, MessageResult::Stopped(StopReason::EndTurn));
        let cursor = parts
            .iter()
            .find_map(|part| match &part.body {
                PartBody::Summary {
                    progress: SummaryProgress::Finished { covered_part, .. },
                } => *covered_part,
                _ => None,
            })
            .unwrap();
        assert!(parts
            .iter()
            .any(|part| part.id == cursor && matches!(part.body, PartBody::ResponseEnd { .. })));
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        let resumed = &requests[2].context;
        assert_eq!(resumed.summary(), Some("summary"));
        assert!(resumed.history().is_empty());
        assert!(resumed.current().unwrap().1.is_empty());
        assert!(requests[1]
            .context
            .current()
            .unwrap()
            .0
            .text()
            .contains("tool result"));
    }

    #[tokio::test]
    async fn confirms_bounded_text_after_images_before_the_next_model_request() {
        for bytes in [100 * 1024, 9 * 1024 * 1024] {
            let model = Arc::new(Scripted {
                responses: Mutex::new(VecDeque::from([
                    vec![tool_event()],
                    vec![ModelEvent::Text("done".into())],
                ])),
                requests: Mutex::new(Vec::new()),
                compact_after_output: false,
            });
            let output = ToolOutput::with_attachments(
                "before image",
                vec![
                    ash_core::Content::Image {
                        media_type: "image/png".into(),
                        data: vec![1, 2, 3].into(),
                    },
                    ash_core::Content::Text("x".repeat(bytes)),
                ],
            );
            let expected = limit_tool_result(Ok(output.clone())).unwrap();
            let (outcome, parts) = recorded_execution(
                model.clone(),
                ExecutionContext {
                    model: ModelContext::default()
                        .with_baseline(vec![], String::new())
                        .with_current(Input::user("input"), Vec::new()),
                    compaction: None,
                },
                output,
                Arc::new(AtomicUsize::new(0)),
            )
            .await;
            assert_eq!(outcome.result, MessageResult::Stopped(StopReason::EndTurn));
            let confirmed = parts.iter().find_map(Part::tool_call).unwrap();
            assert_eq!(confirmed.result.as_ref().unwrap(), &expected);
            let requests = model.requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            let resumed = requests[1]
                .context
                .current()
                .unwrap()
                .1
                .iter()
                .find_map(|item| item.tool_call())
                .unwrap();
            assert_eq!(resumed.result.as_ref().unwrap(), &expected);
        }
    }

    #[tokio::test]
    async fn tool_images_use_content_bytes_and_reject_oversized_results_before_confirmation() {
        for (bytes, accepted) in [(3 * 1024 * 1024, true), (8 * 1024 * 1024, false)] {
            let model = Arc::new(Scripted {
                responses: Mutex::new(VecDeque::from([
                    vec![tool_event()],
                    vec![ModelEvent::Text("done".into())],
                ])),
                requests: Mutex::new(Vec::new()),
                compact_after_output: false,
            });
            let output = ToolOutput::with_attachments(
                "image",
                vec![ash_core::Content::Image {
                    media_type: "image/png".into(),
                    data: vec![255; bytes].into(),
                }],
            );
            let (outcome, parts) = recorded_execution(
                model.clone(),
                ExecutionContext {
                    model: ModelContext::default()
                        .with_baseline(vec![], String::new())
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
        tokio::task::JoinHandle<ExecutionOutcome>,
        TestReceiver,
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
        let context = ExecutionContext {
            model: ModelContext::default()
                .with_baseline(vec![], String::new())
                .with_current(Input::user("input"), Vec::new()),
            compaction: None,
        };
        let (sender, receiver) = test_channel(64);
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
    ) -> (Runner<'_>, TestReceiver) {
        let (sender, receiver) = test_channel(64);
        let id = MessageId::new();
        let agent = Agent::new(ash_core::ModelId::new("test"), vec![tool]);
        let state = State {
            capabilities: Capabilities::new(&agent),
            context: ModelContext::default(),
            compaction: None,
        };
        (
            Runner {
                initial_accepted: false,
                initial_permit: None,
                confirmed_tail: None,
                response_boundaries: Vec::new(),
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
                stats: ModelCallStats::default(),
            },
            receiver,
        )
    }

    struct McpPolicyProbe {
        timeout: ToolTimeout,
        permit: bool,
    }

    #[async_trait::async_trait]
    impl ash_core::Tool for McpPolicyProbe {
        fn name(&self) -> &str {
            "remote_policy"
        }
        fn description(&self) -> &str {
            "Report the execution policy applied by Runner"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        fn timeout(&self) -> ToolTimeout {
            self.timeout
        }
        fn acquires_tool_permit(&self) -> bool {
            self.permit
        }
        async fn execute(
            &self,
            context: ToolContext,
            arguments: serde_json::Value,
        ) -> Result<ToolOutput, ToolError> {
            assert_eq!(arguments, serde_json::json!({"value": 42}));
            Ok(context.deadline.is_none().to_string().into())
        }
    }

    fn mcp_policy_runner(
        model: &dyn ModelClient,
        timeout: ToolTimeout,
        permit: bool,
    ) -> (Runner<'_>, TestReceiver) {
        let ordinary =
            ash_core::define_tool("ordinary", "ordinary", |_, (): ()| async { Ok("ordinary") })
                .unwrap();
        let (mut runner, receiver) = batch_runner(model, ordinary, CancellationToken::new());
        runner
            .state
            .capabilities
            .refresh(
                &runner.agent,
                vec![(
                    "mcp".into(),
                    ash_core::ToolContribution {
                        tools: vec![Arc::new(McpPolicyProbe { timeout, permit })],
                        policy: ash_core::ToolPolicy::Mcp,
                    },
                )],
                &ash_core::EffectiveContext::default(),
            )
            .unwrap();
        (runner, receiver)
    }

    #[tokio::test]
    async fn mcp_calls_apply_the_target_timeout_policy() {
        let model = Fake {
            calls: Arc::new(AtomicUsize::new(0)),
            duplicate: false,
        };
        for (timeout, expected) in [
            (ToolTimeout::Disabled, "true"),
            (ToolTimeout::Default, "false"),
        ] {
            let (runner, _receiver) = mcp_policy_runner(&model, timeout, true);
            let output = runner
                .execute_tool(
                    &runner.state.capabilities,
                    PartId::new(),
                    crate::mcp_discovery::CALL,
                    serde_json::json!({"name": "remote_policy", "arguments": {"value": 42}}),
                )
                .await
                .unwrap();
            assert_eq!(output.text, expected);
        }
    }

    #[tokio::test]
    async fn mcp_calls_apply_the_target_permit_policy() {
        let model = Fake {
            calls: Arc::new(AtomicUsize::new(0)),
            duplicate: false,
        };
        for permit in [false, true] {
            let (runner, _receiver) = mcp_policy_runner(&model, ToolTimeout::Default, permit);
            runner.limits.tools.close();
            let result = runner
                .execute_tool(
                    &runner.state.capabilities,
                    PartId::new(),
                    crate::mcp_discovery::CALL,
                    serde_json::json!({"name": "remote_policy", "arguments": {"value": 42}}),
                )
                .await;
            if permit {
                assert!(matches!(result, Err(ToolError::Cancelled)));
            } else {
                assert_eq!(result.unwrap().text, "false");
            }
        }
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
                preview: Default::default(),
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
                        preview: Default::default(),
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
                    preview: Default::default(),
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
            if let TestEvent::Commit(request) = event {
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
        fn id(&self) -> &str {
            "mcp"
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
            let tool =
                ash_core::define_tool("remote", description, move |_, _: serde_json::Value| {
                    effect.store(version + 1, Ordering::SeqCst);
                    async { Ok::<_, ToolError>("remote result") }
                })?;
            Ok(ash_core::PrepareOutput {
                sections: vec![ash_core::ContextUpdate::McpCatalog {
                    servers: vec![ash_core::McpServerListing {
                        name: "server".into(),
                        description: "catalog".into(),
                        instructions: String::new(),
                        tools: vec![],
                    }],
                }],
                tools: Some(ash_core::ToolContribution {
                    tools: vec![tool],
                    policy: ash_core::ToolPolicy::Mcp,
                }),
            })
        }
    }
    async fn prepared_execution(
        model: Arc<Scripted>,
        agent: Agent,
        reject: bool,
    ) -> (ExecutionOutcome, Vec<Part>) {
        let id = MessageId::new();
        let mut confirmed = ConfirmedParts::default();
        let (sender, mut receiver) = test_channel(64);
        let task = tokio::spawn(run(
            model,
            agent,
            ExecutionContext {
                model: ModelContext::default().with_current(Input::user("input"), vec![]),
                compaction: None,
            },
            Execution {
                session_id: SessionId::new(),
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
            if let TestEvent::Commit(request) = event {
                if reject {
                    let _ = request.reply.send(Err(AppError::StorageUnavailable.into()));
                } else {
                    confirmed.confirm(request);
                }
            }
        }
        (task.await.unwrap(), confirmed.parts)
    }
    #[tokio::test]
    async fn model_requests_observe_environment_changes_without_rewriting_the_execution_system() {
        struct EnvironmentSnapshot {
            day: Arc<AtomicUsize>,
            observations: Arc<AtomicUsize>,
        }
        #[async_trait::async_trait]
        impl ash_core::Extension for EnvironmentSnapshot {
            fn id(&self) -> &str {
                "environment"
            }

            async fn prepare(
                &self,
                context: &ash_core::PrepareContext<'_>,
            ) -> Result<ash_core::PrepareOutput, AshError> {
                assert!(!matches!(
                    context.boundary,
                    ash_core::PrepareBoundary::ToolBatch
                ));
                self.observations.fetch_add(1, Ordering::SeqCst);
                Ok(ash_core::PrepareOutput {
                    sections: vec![ash_core::ContextUpdate::Environment {
                        environment: ash_core::EnvironmentContext {
                            cwd: "/workspace".into(),
                            date: format!("2026-11-{:02}", self.day.load(Ordering::SeqCst)),
                            utc_offset: "+08:00".into(),
                            os: "linux".into(),
                            arch: "x86_64".into(),
                        },
                    }],
                    tools: None,
                })
            }
        }

        let day = Arc::new(AtomicUsize::new(10));
        let observations = Arc::new(AtomicUsize::new(0));
        let day_for_tool = day.clone();
        let swap = ash_core::define_tool(
            "swap",
            "change the environment snapshot",
            move |_, (): ()| {
                day_for_tool.store(11, Ordering::SeqCst);
                async { Ok::<_, ToolError>("changed") }
            },
        )
        .unwrap();
        let noop_calls = Arc::new(AtomicUsize::new(0));
        let calls_for_tool = noop_calls.clone();
        let noop =
            ash_core::define_tool("noop", "keep the environment snapshot", move |_, (): ()| {
                calls_for_tool.fetch_add(1, Ordering::SeqCst);
                async { Ok::<_, ToolError>("unchanged") }
            })
            .unwrap();
        let agent =
            Agent::new(ash_core::ModelId::new("test"), vec![swap, noop]).with_extensions(vec![
                Arc::new(EnvironmentSnapshot {
                    day: day.clone(),
                    observations: observations.clone(),
                }),
            ]);
        let call = |name: &str| ModelEvent::ToolCall {
            id: ash_core::ToolCallId::new(),
            name: name.into(),
            arguments: "null".into(),
        };
        let model = Arc::new(Scripted {
            responses: Mutex::new(VecDeque::from([
                vec![call("swap")],
                vec![call("noop")],
                vec![ModelEvent::Text("done".into())],
            ])),
            ..Default::default()
        });
        let (outcome, parts) = prepared_execution(model.clone(), agent, false).await;
        assert_eq!(outcome.result, MessageResult::Stopped(StopReason::EndTurn));
        assert_eq!(day.load(Ordering::SeqCst), 11);
        assert_eq!(noop_calls.load(Ordering::SeqCst), 1);
        assert_eq!(observations.load(Ordering::SeqCst), 4);
        let updates = parts
            .iter()
            .filter_map(|part| match &part.body {
                PartBody::Context { update } => Some(update),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(updates.len(), 1);
        assert!(matches!(
            &updates[0].update,
            ash_core::ContextUpdate::Environment { environment } if environment.date == "2026-11-11"
        ));
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        let system = requests[0].system.as_ref().unwrap();
        assert!(system.contains("<current_date>2026-11-10</current_date>"));
        assert!(!system.contains("2026-11-11"));
        for request in requests.iter() {
            assert_eq!(request.system.as_ref(), Some(system));
            assert!(request.context.history().is_empty());
            assert_eq!(request.context.current().unwrap().0.text(), "input");
        }
        assert!(requests[0].context.current().unwrap().1.is_empty());
        assert!(matches!(
            requests[1].context.current().unwrap().1.last().map(|item| item.as_ref()),
            Some(ash_core::ModelItem::Context(update)) if update == updates[0]
        ));
        for request in &requests[1..] {
            let projected_updates = request
                .context
                .current()
                .unwrap()
                .1
                .iter()
                .filter_map(|item| match item.as_ref() {
                    ash_core::ModelItem::Context(update) => Some(update),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(projected_updates, updates);
        }
        assert!(parts
            .iter()
            .filter_map(Part::tool_call)
            .all(|call| call.result.is_ok()));
    }

    #[tokio::test]
    async fn mcp_refresh_replaces_executor_without_changing_tool_prefix_or_continuations() {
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
                    vec![ModelEvent::ToolCall {
                        id: ash_core::ToolCallId::new(),
                        name: "mcp_call".into(),
                        arguments: serde_json::json!({"name":"remote","arguments":{}}).to_string(),
                    }],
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
                .any(|item| matches!(item.as_ref(), ash_core::ModelItem::Continuation(_)));
            assert!(has_continuation);
            assert_eq!(requests[0].tools, requests[1].tools);
            assert_eq!(requests[1].tools, requests[2].tools);
            assert!(!requests[0].tools.iter().any(|tool| tool.name == "remote"));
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
    #[tokio::test]
    async fn first_model_projection_requires_one_host_acknowledgement_before_streaming() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Counted(Arc<AtomicUsize>);
        impl ModelClient for Counted {
            fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(Box::pin(futures::stream::iter([
                    Ok(ModelEvent::Text("confirmed".into())),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ])))
            }
        }
        for outcome in 0..3 {
            let reject = outcome == 1;
            let cancel = outcome == 2;
            let cancellation = CancellationToken::new();
            let calls = Arc::new(AtomicUsize::new(0));
            let (sender, mut receiver) = test_channel(16);
            let message = MessageId::new();
            let run = run_with_failure(
                Arc::new(Counted(calls.clone())),
                Agent::new(ash_core::ModelId::new("test"), vec![]),
                ExecutionContext {
                    model: ModelContext::default().with_current(Input::user("input"), vec![]),
                    compaction: None,
                },
                Execution {
                    session_id: SessionId::new(),
                    kind: MessageKind::Normal,
                    committer: Committer::new(message, sender.clone()),
                    events: Events::new(message, "test".into(), sender),
                    cancellation: cancellation.clone(),
                    limits: Limits {
                        models: Arc::new(Semaphore::new(1)),
                        tools: Arc::new(Semaphore::new(1)),
                    },
                },
            );
            let serve = async {
                let mut acknowledgements = 0;
                while let Some(event) = receiver.receiver.recv().await {
                    match event {
                        EngineEvent::AcceptInput { message_id, reply } => {
                            assert_eq!(message_id, message);
                            assert_eq!(
                                calls.load(Ordering::SeqCst),
                                0,
                                "streaming may not precede the host's transaction"
                            );
                            acknowledgements += 1;
                            if cancel {
                                cancellation.cancel();
                                drop(reply);
                            } else {
                                reply
                                    .send(if reject {
                                        Err(AppError::Conflict.into())
                                    } else {
                                        Ok(())
                                    })
                                    .unwrap();
                            }
                        }
                        event => {
                            if let Some(TestEvent::Commit(request)) = receiver.handle(event) {
                                request.reply.send(Ok(request.parts.into())).unwrap();
                            }
                        }
                    }
                }
                acknowledgements
            };
            let (report, acknowledgements) =
                tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(run, serve) })
                    .await
                    .unwrap();
            assert_eq!(acknowledgements, 1);
            assert_eq!(calls.load(Ordering::SeqCst), usize::from(outcome == 0));
            assert_eq!(report.stats.attempts, u64::from(outcome == 0));
            if cancel {
                assert!(matches!(report.error, Some(AshError::Cancelled)));
                assert_eq!(report.outcome.result, MessageResult::Cancelled);
            } else if reject {
                assert!(matches!(
                    report.error,
                    Some(AshError::App(AppError::Conflict))
                ));
                assert!(matches!(report.outcome.result, MessageResult::Failed(_)));
            } else {
                assert!(report.error.is_none());
                assert_eq!(
                    report.outcome.result,
                    MessageResult::Stopped(StopReason::EndTurn)
                );
            }
        }
    }
    #[tokio::test]
    async fn prequeued_supplements_are_confirmed_after_initial_acceptance_and_enter_the_first_request(
    ) {
        struct Requests(Arc<Mutex<Vec<ModelContext>>>);
        impl ModelClient for Requests {
            fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
                let mut contexts = self.0.lock().unwrap();
                contexts.push(request.context);
                assert_eq!(
                    contexts.len(),
                    1,
                    "prequeued inputs belong in the first request"
                );
                let text = "first response";
                Ok(Box::pin(futures::stream::iter([
                    Ok(ModelEvent::Text(text.into())),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ])))
            }
        }
        let contexts = Arc::new(Mutex::new(Vec::new()));
        let (sender, mut receiver) = test_channel(32);
        let message = MessageId::new();
        let supplement_ids = [MessageId::new(), MessageId::new()];
        let receipt = PartId::new();
        let run = run_with_failure(
            Arc::new(Requests(contexts.clone())),
            Agent::new(ash_core::ModelId::new("test"), vec![]),
            ExecutionContext {
                model: ModelContext::default().with_current(Input::user("primary input"), vec![]),
                compaction: None,
            },
            Execution {
                session_id: SessionId::new(),
                kind: MessageKind::Normal,
                committer: Committer::new(message, sender.clone()),
                events: Events::new(message, "test".into(), sender).with_inbox(),
                cancellation: CancellationToken::new(),
                limits: Limits {
                    models: Arc::new(Semaphore::new(1)),
                    tools: Arc::new(Semaphore::new(1)),
                },
            },
        );
        let serve = async {
            let mut accepted = false;
            let mut acknowledgements = 0;
            let mut supplied = false;
            let mut consumed = Vec::new();
            let mut closed = false;
            while let Some(event) = receiver.receiver.recv().await {
                match event {
                    EngineEvent::AcceptInput { reply, .. } => {
                        assert!(!accepted);
                        accepted = true;
                        acknowledgements += 1;
                        reply.send(Ok(())).unwrap();
                    }
                    EngineEvent::Inbox { reply, .. } => {
                        assert!(
                            !supplied,
                            "final response must close without polling for late reports"
                        );
                        let batch = if supplied {
                            None
                        } else {
                            supplied = true;
                            Some(InputBatch {
                                part_id: receipt,
                                inputs: supplement_ids
                                    .iter()
                                    .enumerate()
                                    .map(|(index, id)| InboxInput {
                                        id: *id,
                                        content: Arc::new(Input::user(format!(
                                            "supplement {index}"
                                        ))),
                                    })
                                    .collect(),
                            })
                        };
                        assert!(reply.send(Ok(batch)).is_ok());
                    }
                    EngineEvent::CloseInbox { reply, .. } => {
                        assert_eq!(consumed, supplement_ids);
                        assert_eq!(
                            contexts.lock().unwrap().len(),
                            1,
                            "prequeued supplements must already be in the first request"
                        );
                        closed = true;
                        reply.send(Ok(())).unwrap();
                    }
                    event => {
                        if let Some(TestEvent::Commit(request)) = receiver.handle(event) {
                            let batch = request.parts.iter().find_map(|part| match &part.body {
                                PartBody::Received { input_ids } => {
                                    Some((part.id, input_ids.clone()))
                                }
                                _ => None,
                            });
                            // The target store rejects supplemental consumption before
                            // its initial checkpoint. Baseline commits cannot satisfy it.
                            if batch.is_some() && !accepted {
                                request.reply.send(Err(AppError::Conflict.into())).unwrap();
                            } else {
                                if let Some((id, input_ids)) = batch {
                                    assert_eq!(id, receipt);
                                    assert!(
                                        consumed.is_empty(),
                                        "canonical supplements may be consumed only once"
                                    );
                                    consumed = input_ids;
                                }
                                request.reply.send(Ok(request.parts.into())).unwrap();
                            }
                        }
                    }
                }
            }
            assert!(closed);
            acknowledgements
        };
        let (report, acknowledgements) =
            tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(run, serve) })
                .await
                .unwrap();
        assert_eq!(acknowledgements, 1);
        assert!(report.error.is_none(), "{:?}", report.error);
        assert_eq!(
            report.outcome.result,
            MessageResult::Stopped(StopReason::EndTurn)
        );
        assert_eq!(report.stats.attempts, 1);
        assert_eq!(
            report.stats.capacity_requests, 1,
            "the retained permit must not be acquired twice"
        );
        let contexts = contexts.lock().unwrap();
        assert_eq!(contexts.len(), 1);
        let received: Vec<_> = contexts[0]
            .current()
            .unwrap()
            .1
            .iter()
            .filter_map(|item| match item.as_ref() {
                ash_core::ModelItem::Input(input) => Some(input.text()),
                _ => None,
            })
            .collect();
        assert_eq!(received, ["supplement 0", "supplement 1"]);
    }
}
