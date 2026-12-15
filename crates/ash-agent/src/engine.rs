pub use crate::compaction::CompactionPlan;
use crate::{
    capabilities::Capabilities,
    compaction::{self, CompactionPressure},
    context::context_bytes,
    Agent,
};
use ash_core::{
    AppError, AshError, BudgetCheckpoint, CancellationToken, ItemId, MessageKind, ModelClient,
    ModelContext, ModelEvent, ModelRequest, ModelStream, ModelUsage, Part, PartBody, PartId,
    PreparedModelRequest, PromptPrefix, ProtocolError, ProviderData, RequestEstimate, RequestScope,
    SessionId, StopReason, ToolContext, ToolError, ToolOutput, ToolProgress, ToolTimeout, TurnId,
    TurnResult, Usage,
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
mod output;
pub use channel::{channel, Receiver, Sender};
pub use inbox::{InboxInput, InputBatch};
pub(super) use output::limit_tool_result;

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

#[derive(Clone, Copy, Debug)]
pub enum RetryCause {
    ProviderUnavailable,
    Truncated,
}

#[derive(Clone, Copy, Debug)]
pub struct RetryAttempt {
    pub attempt: u32,
    pub max_attempts: u32,
    pub cause: RetryCause,
}

pub enum EngineEvent {
    /// The prepared normal request is ready to stream. This confirms model-input
    /// projection, not network delivery; the host must atomically accept or reject it.
    AcceptInput {
        turn_id: TurnId,
        reply: oneshot::Sender<Result<(), AshError>>,
    },
    /// The engine intends to reissue the same prepared request. The host may
    /// veto if it cannot safely settle the previous attempt's exposed tail.
    Retry {
        turn_id: TurnId,
        attempt: RetryAttempt,
        reply: oneshot::Sender<Result<bool, AshError>>,
    },
    Inbox {
        turn_id: TurnId,
        reply: oneshot::Sender<Result<Option<InputBatch>, AshError>>,
    },
    CloseInbox {
        turn_id: TurnId,
        reply: oneshot::Sender<Result<(), AshError>>,
    },
    Commit(CommitRequest),
    Stage {
        turn_id: TurnId,
        parts: Arc<[Part]>,
    },
    Change {
        turn_id: TurnId,
        changes: Vec<PartChange>,
        usage: Usage,
    },
    Inspect {
        turn_id: TurnId,
        reply: oneshot::Sender<Result<Vec<Part>, AshError>>,
    },
    Tool {
        turn_id: TurnId,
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
type HistoricalQuotes = dyn Fn(ash_core::TurnCursor, usize) -> futures::future::BoxFuture<'static, Result<String, AshError>>
    + Send
    + Sync;

#[derive(Clone)]
pub struct Events {
    turn_id: TurnId,
    route: String,
    inbox: Option<inbox::Inbox>,
    tools_hash: Option<String>,
    historical_quotes: Option<Arc<HistoricalQuotes>>,
    retain_truncated_tail: bool,
    report_retries: bool,
    automatic_compaction: bool,
    confirmed_prefix_compaction: bool,
    request_payload_limit: usize,
    context_byte_limit: usize,
    sender: Sender,
}
impl Events {
    pub fn new(turn_id: TurnId, route: String, sender: Sender) -> Self {
        Self {
            turn_id,
            inbox: None,
            route,
            tools_hash: None,
            historical_quotes: None,
            retain_truncated_tail: false,
            report_retries: false,
            automatic_compaction: true,
            confirmed_prefix_compaction: false,
            request_payload_limit: MAX_OUTPUT_BYTES,
            context_byte_limit: MAX_OUTPUT_BYTES,
            sender,
        }
    }
    /// Let the host settle the exposed tail when retries end without a provider
    /// stop event, instead of confirming those parts as a normal response.
    pub fn with_unconfirmed_truncation(mut self) -> Self {
        self.retain_truncated_tail = true;
        self
    }
    /// Require a complete request instead of rewriting the prefix to fit.
    pub fn without_automatic_compaction(mut self) -> Self {
        self.automatic_compaction = false;
        self
    }
    /// Compact only the entire confirmed current exchange at its latest response
    /// boundary. The host must resolve that boundary to its exact durable cut.
    pub fn with_confirmed_prefix_compaction(mut self) -> Self {
        self.automatic_compaction = true;
        self.confirmed_prefix_compaction = true;
        self
    }
    /// Bound resident context and its encoded request independently of output and tokens.
    pub fn with_request_byte_limits(mut self, context: usize, encoded: usize) -> Self {
        self.context_byte_limit = context;
        self.request_payload_limit = encoded;
        self
    }
    pub fn with_reported_retries(mut self) -> Self {
        self.report_retries = true;
        self
    }

    async fn begin_retry(&self, attempt: RetryAttempt) -> Result<bool, AshError> {
        let (reply, result) = oneshot::channel();
        self.sender
            .send(EngineEvent::Retry {
                turn_id: self.turn_id,
                attempt,
                reply,
            })
            .await?;
        result.await.map_err(|_| AppError::StorageUnavailable)?
    }

    pub fn with_inbox(mut self) -> Self {
        self.inbox = Some(inbox::Inbox::new(self.turn_id, self.sender.clone()));
        self
    }
    /// Read historical quotes at the confirmed cursor from the host's selected path.
    pub fn with_historical_quotes<F, Fut>(mut self, load: F) -> Self
    where
        F: Fn(ash_core::TurnCursor, usize) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<String, AshError>> + Send + 'static,
    {
        self.historical_quotes = Some(Arc::new(move |cursor, bytes| Box::pin(load(cursor, bytes))));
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
                turn_id: self.turn_id,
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
            sent = self.sender.send(EngineEvent::AcceptInput { turn_id: self.turn_id, reply }) => {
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
                turn_id: self.turn_id,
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
                turn_id: self.turn_id,
                part: Box::new(part),
            })
            .await;
    }
}
pub struct CommitRequest {
    pub turn_id: TurnId,
    pub part_ids: Vec<PartId>,
    pub usage: Usage,
    pub reply: oneshot::Sender<Result<Arc<[Part]>, AshError>>,
}
/// One owner, one outstanding commit; finishing consumes the capability.
pub struct Committer {
    turn_id: TurnId,
    sender: Sender,
}
impl Committer {
    pub fn new(turn_id: TurnId, sender: Sender) -> Self {
        Self { turn_id, sender }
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
                turn_id: self.turn_id,
                parts: parts.into(),
            })
            .await
            .map_err(|_| AppError::StorageUnavailable)?;
        self.sender
            .send(EngineEvent::Commit(CommitRequest {
                turn_id: self.turn_id,
                part_ids,
                usage,
                reply,
            }))
            .await
            .map_err(|_| AppError::StorageUnavailable)?;
        result.await.map_err(|_| AppError::StorageUnavailable)?
    }
    pub fn finish(self, result: TurnResult, usage: Usage) -> ExecutionOutcome {
        ExecutionOutcome {
            turn_id: self.turn_id,
            result,
            usage,
        }
    }
}
pub struct ExecutionOutcome {
    pub turn_id: TurnId,
    pub result: TurnResult,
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
/// Execution result plus the original typed failure.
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
    fields(session_id = %execution.session_id, execution_id = %execution.committer.turn_id)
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
        context_byte_limit: events.context_byte_limit,
        capabilities: Capabilities::new(&agent),
        context: context.model,
        compaction: context.compaction.map(Arc::new),
    };
    let mut runner = Runner {
        initial_accepted: false,
        initial_permit: None,
        confirmed_tail: None,
        response_boundaries: Vec::new(),
        last_prompt: None,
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
            .map(|_| TurnResult::Stopped(StopReason::EndTurn))
    } else {
        async {
            runner.prepare(ash_core::PrepareBoundary::Start).await?;
            runner.run_loop().await
        }
        .await
    };
    let (result, error) = match result {
        Ok(result) => (result, None),
        Err(AshError::Cancelled) => (TurnResult::Cancelled, Some(AshError::Cancelled)),
        Err(error) => (TurnResult::Failed(error.to_string()), Some(error)),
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
    confirmed_tail: Option<ItemId>,
    response_boundaries: Vec<ItemId>,
    last_prompt: Option<PromptPrefix>,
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
    context_byte_limit: usize,
    capabilities: Capabilities,
    context: ModelContext,
    compaction: Option<Arc<CompactionPlan>>,
}

struct PreparedRequest<'a> {
    adapter: PreparedModelRequest<'a>,
    source: ModelRequest,
    estimate: RequestEstimate,
    tokens: usize,
    prune_checked: bool,
}

impl PreparedRequest<'_> {
    // A requested output preference is not necessarily the final wire reserve.
    fn wire_input_budget(&self, context_window: usize) -> usize {
        self.adapter.estimate().input_budget(context_window)
    }
}

/// Parts and the exact candidate state derived from them travel together to confirmation.
struct ValidatedTransition {
    parts: Vec<Part>,
    next: State,
}

/// Error recorded for a tool proposal invalidated before admission.
pub const TOOL_CONTEXT_CHANGED: &str = "Not executed: instructions changed. Read the following context update and decide again for the entire tool batch.";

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
                PartBody::Output(ash_core::ItemBody::ContextBaseline { values, system }) => {
                    self.context.reset_baseline(values.clone(), system.clone())
                }
                PartBody::Output(ash_core::ItemBody::ResponseEnd { budget }) => {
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
            parts.push(Part::new(ash_core::ItemBody::ContinuationReset));
            self.context
                .append_current([Arc::new(ash_core::ModelItem::ContinuationReset)])?;
        }
        self.validate()?;
        Ok(ValidatedTransition { parts, next: self })
    }

    fn validate(&self) -> Result<(), AshError> {
        crate::extension::validate_catalogs(&self.context.effective_context())?;
        if context_bytes(&self.context).saturating_add(self.context.system().map_or(0, str::len))
            > self.context_byte_limit
        {
            return Err(AppError::PayloadTooLarge.into());
        }
        Ok(())
    }
}

impl<'a> Runner<'a> {
    fn current_compaction(&self, budget: usize) -> Result<Option<Arc<CompactionPlan>>, AshError> {
        if !self.events.automatic_compaction {
            return Ok(None);
        }
        let context = &self.state.context;
        if self.events.confirmed_prefix_compaction {
            let Some(tail) = self.confirmed_tail else {
                return Ok(None);
            };
            if self.response_boundaries.last() != Some(&tail)
                || !context.current().is_some_and(|(_, items)| {
                    matches!(
                        items.last().map(AsRef::as_ref),
                        Some(ash_core::ModelItem::ResponseEnd)
                    )
                })
            {
                return Ok(None);
            }
            return Ok(
                CompactionPlan::for_execution(context, self.committer.turn_id, Some(tail))
                    .map(Arc::new),
            );
        }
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
                    self.committer.turn_id,
                    self.response_boundaries[index],
                    count,
                )
                .map(Arc::new));
            }
            return Ok(None);
        }
        Ok(
            CompactionPlan::for_execution(context, self.committer.turn_id, self.confirmed_tail)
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
                    .map(|update| Part::new(ash_core::ItemBody::Context { update })),
            );
            let max_context_tokens = self.agent.max_context_tokens();
            let admission = match next.transition(&self.agent, &self.events.route, parts) {
                Ok(transition) => {
                    let prepared = self.prepare_conversation(
                        self.request_with(&transition.next, transition.next.context.clone()),
                    )?;
                    let tokens = prepared.tokens;
                    let budget = prepared.wire_input_budget(max_context_tokens);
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
            turn_id: self.committer.turn_id,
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
            vec![Part::new(ash_core::ItemBody::ContextBaseline {
                values,
                system,
            })]
        } else {
            updates
                .into_iter()
                .map(|update| Part::new(ash_core::ItemBody::Context { update }))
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

    fn prepare_conversation(
        &mut self,
        request: ModelRequest,
    ) -> Result<PreparedRequest<'a>, ProtocolError> {
        let mut original = self.prepare_request(request)?;
        let window = self.agent.max_context_tokens();
        if self.events.automatic_compaction
            && (compaction::pressure(original.tokens, original.wire_input_budget(window))
                != CompactionPressure::None
                || self.validate_payload(&original.adapter).is_err())
        {
            if let Some(candidate) = self.try_light_prune(&mut original)? {
                return Ok(candidate);
            }
        }
        Ok(original)
    }

    fn try_light_prune(
        &mut self,
        original: &mut PreparedRequest<'_>,
    ) -> Result<Option<PreparedRequest<'a>>, ProtocolError> {
        original.prune_checked = true;
        let Some(original_prefix) = original.adapter.prompt_prefix() else {
            return Ok(None);
        };
        // Across execution boundaries there is no observed prefix. Assume the
        // unchanged request is fully warm rather than guessing that it is cold.
        let warm = self
            .last_prompt
            .clone()
            .unwrap_or_else(|| original_prefix.clone());
        let unchanged_hits = warm.shared_tokens(original_prefix);
        let window = self.agent.max_context_tokens();
        for (index, from) in compaction::prune_offsets(&original.source.context)
            .into_iter()
            .rev()
            .take(compaction::MAX_PRUNE_CANDIDATES)
            .enumerate()
        {
            let mut candidate = self.prepare_request(ModelRequest {
                context: compaction::prune_tool_results(&original.source.context, from),
                ..original.source.clone()
            })?;
            let budget = candidate.wire_input_budget(window);
            if candidate.tokens >= original.tokens
                || candidate.tokens > compaction::light_target(budget)
                || self.validate_payload(&candidate.adapter).is_err()
            {
                continue;
            }
            let Some(prefix) = candidate.adapter.prompt_prefix() else {
                continue;
            };
            let hits = warm.shared_tokens(prefix);
            if !compaction::meets_light_cost(
                original_prefix.input_tokens(),
                unchanged_hits,
                prefix.input_tokens(),
                hits,
            ) {
                continue;
            }
            candidate.prune_checked = true;
            tracing::debug!(
                phase = "tool_results_pruned",
                replaced = index + 1,
                before_tokens = original.tokens,
                after_tokens = candidate.tokens,
                unchanged_hits,
                candidate_hits = hits,
            );
            return Ok(Some(candidate));
        }
        Ok(None)
    }

    fn reject_request(&mut self, error: AshError) -> AshError {
        self.stats.request_rejections = self.stats.request_rejections.saturating_add(1);
        tracing::debug!(
            phase = "request_rejected",
            rejections = self.stats.request_rejections
        );
        error
    }

    fn validate_payload(&self, prepared: &PreparedModelRequest<'_>) -> Result<(), AshError> {
        if prepared
            .estimate()
            .payload_bytes
            .is_some_and(|bytes| bytes > self.events.request_payload_limit)
        {
            return Err(AppError::PayloadTooLarge.into());
        }
        Ok(())
    }

    fn check_payload(&mut self, prepared: &PreparedModelRequest<'_>) -> Result<(), AshError> {
        self.validate_payload(prepared)
            .map_err(|error| self.reject_request(error))
    }

    async fn run_loop(&mut self) -> Result<TurnResult, AshError> {
        loop {
            if self.cancellation.is_cancelled() {
                return Err(AshError::Cancelled);
            }
            let request = match self.receive().await? {
                Some(prepared) => prepared,
                None => {
                    self.prepare(ash_core::PrepareBoundary::ModelRequest)
                        .await?;
                    self.prepare_conversation(self.request(self.state.context.clone()))?
                }
            };
            let budget = request.wire_input_budget(self.agent.max_context_tokens());
            let tokens = request.tokens;
            let pressure = if self.validate_payload(&request.adapter).is_err() {
                CompactionPressure::Overflow
            } else if compaction::needs_window_rebuild(tokens, budget) {
                compaction::pressure(tokens, budget)
            } else {
                CompactionPressure::None
            };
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
                    drop(request);
                    self.compact_prepared(self.state.clone(), tokens, budget)
                        .await?
                } else {
                    if tokens > budget {
                        return Err(self.reject_request(
                            compaction::CompactionError::InputLimit { tokens, budget }.into(),
                        ));
                    }
                    request
                };
            let (response, sent_estimate, sent_scope) =
                self.conversation_response(prepared).await?;
            match response {
                ModelResponse::Cancelled { .. } => return Err(AshError::Cancelled),
                ModelResponse::Failed { error, .. } => return Err(error),
                ModelResponse::Truncated { content, .. } => {
                    if !self.events.retain_truncated_tail {
                        self.output(content, false, None).await?;
                    }
                    return Ok(TurnResult::Truncated);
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
                        return Ok(TurnResult::Yielded);
                    }
                    if !tools {
                        if let Some(inbox) = &self.events.inbox {
                            inbox.close().await?;
                        }
                        return Ok(TurnResult::Stopped(reason));
                    }
                }
            }
        }
    }
    async fn conversation_response(
        &mut self,
        mut prepared: PreparedRequest<'a>,
    ) -> Result<(ModelResponse, RequestEstimate, RequestScope), AshError> {
        let mut recovered = false;
        loop {
            let budget = prepared.wire_input_budget(self.agent.max_context_tokens());
            let scope = RequestScope::capture(
                prepared.source.view(),
                &self.events.route,
                prepared.adapter.budget_key(),
            );
            let prompt = prepared.adapter.prompt_prefix().cloned();
            // Keep the source for a possible model-free retry. The adapter itself
            // is consumed by the call and cannot be prepared from a rejected body.
            let prune_checked = prepared.prune_checked;
            let source = prepared.source;
            let response = self.call(prepared.adapter, true).await?;
            if matches!(
                &response,
                ModelResponse::Stopped {
                    reason: StopReason::EndTurn,
                    ..
                }
            ) {
                self.last_prompt = prompt;
            }
            if self.events.automatic_compaction
                && matches!(
                    &response,
                    ModelResponse::Failed {
                        error: AshError::Protocol(ProtocolError::ContextLimit { .. }),
                        ..
                    }
                )
                && !recovered
            {
                if !prune_checked && !compaction::prune_offsets(&source.context).is_empty() {
                    let mut original = self.prepare_request(source)?;
                    if let Some(candidate) = self.try_light_prune(&mut original)? {
                        prepared = candidate;
                        continue;
                    }
                }
                let execution = self.current_compaction(budget)?;
                self.state.compaction = CompactionPressure::Overflow
                    .select_plan(self.state.compaction.clone(), || execution);
                if self.state.compaction.is_some() {
                    prepared = self.compact().await?;
                    recovered = true;
                    continue;
                }
            }
            return Ok((response, prepared.estimate, scope));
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
            let Some(cause) = retry_cause(&response).filter(|_| *attempts_left > 0) else {
                return Ok(response);
            };
            if stream_tail {
                if self.events.report_retries {
                    let next = attempt + 2;
                    if !self
                        .events
                        .begin_retry(RetryAttempt {
                            attempt: next,
                            max_attempts: next + *attempts_left as u32 - 1,
                            cause,
                        })
                        .await?
                    {
                        return Ok(response);
                    }
                } else {
                    self.events.replace_parts(Vec::new(), self.usage).await;
                }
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
        parts.push(Part::new(ash_core::ItemBody::ResponseEnd {
            budget: checkpoint,
        }));
        let mut next = self.state.clone();
        if execute {
            if !self.agent.extensions.is_empty() {
                let (prepared, updates) = self
                    .preparation(ash_core::PrepareBoundary::ToolBatch)
                    .await?;
                next = prepared;
                if !updates.is_empty() {
                    for part in &mut parts {
                        if let PartBody::Output(ash_core::ItemBody::Tool { progress, .. }) =
                            &mut part.body
                        {
                            let input = match progress {
                                ToolProgress::Preparing { input_text } => {
                                    serde_json::from_str(input_text).unwrap_or_default()
                                }
                                ToolProgress::Running { input }
                                | ToolProgress::Finished { input, .. } => input.clone(),
                            };
                            *progress = ToolProgress::Finished {
                                input,
                                result: Err(TOOL_CONTEXT_CHANGED.into()),
                            };
                            part.provider = None;
                        }
                    }
                    parts.extend(
                        updates
                            .into_iter()
                            .map(|update| Part::new(ash_core::ItemBody::Context { update })),
                    );
                    parts.push(Part::new(ash_core::ItemBody::ContinuationReset));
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
            let tail = match parts.last() {
                Some(Part {
                    body: PartBody::Received { input_ids },
                    ..
                }) => Some(*input_ids.last().ok_or(AppError::Conflict)?),
                Some(part) => Some(ItemId::from(uuid::Uuid::from(part.id))),
                None => None,
            };
            let new_boundaries = parts
                .iter()
                .filter(|part| {
                    matches!(
                        part.body,
                        PartBody::Output(ash_core::ItemBody::ResponseEnd { .. })
                    )
                })
                .map(|part| ItemId::from(uuid::Uuid::from(part.id)))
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
        let PartBody::Output(ash_core::ItemBody::Tool {
            name,
            preview,
            progress,
            ..
        }) = &mut part.body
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
        let PartBody::Output(ash_core::ItemBody::Tool {
            preview, progress, ..
        }) = &mut part.body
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
            turn_id: self.committer.turn_id,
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
    async fn compact_manual(&mut self) -> Result<(), AshError> {
        // Price the uncompressed request with the current tool schemas too. Pending
        // context is observed again after the summary; no candidate is installed here.
        let (next, _) = self
            .preparation(ash_core::PrepareBoundary::ModelRequest)
            .await?;
        self.compact_state(next).await.map(|_| ())
    }

    async fn compact(&mut self) -> Result<PreparedRequest<'a>, AshError> {
        self.compact_state(self.state.clone()).await
    }

    async fn compact_state(&mut self, state: State) -> Result<PreparedRequest<'a>, AshError> {
        let request = self.request_with(&state, state.context.clone());
        let PreparedRequest {
            adapter,
            estimate,
            tokens,
            ..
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
    ) -> Result<PreparedRequest<'a>, AshError> {
        // A summary is a different request and must obtain its own capacity.
        // Do not keep the initial conversation permit across its model call.
        drop(self.initial_permit.take());
        let plan = state
            .compaction
            .clone()
            .ok_or_else(|| AshError::Config("no complete history prefix to compact".into()))?;
        let started = Instant::now();
        let mut part = Part::new(ash_core::ItemBody::Summary {
            progress: ash_core::ItemSummary::Running {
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
            let (next, prepared) = self.compacted_state(next, &summary, before)?;
            self.retain_historical_quotes(plan.covered, before, summary, next, prepared)
                .await
        }
        .await;
        let elapsed_seconds = started.elapsed().as_secs();
        let progress = match &result {
            Ok((text, _, _)) => ash_core::ItemSummary::Finished {
                text: text.clone(),
                covered: plan.covered,
                elapsed_seconds,
            },
            Err(AshError::Cancelled) => ash_core::ItemSummary::Cancelled { elapsed_seconds },
            Err(error) => ash_core::ItemSummary::Failed {
                elapsed_seconds,
                error: error.to_string(),
            },
        };
        part.body = PartBody::Output(ash_core::ItemBody::Summary { progress });
        let mut parts = vec![part];
        let (next, prepared) = match result {
            Ok((_, next, prepared)) => {
                parts.push(Part::new(ash_core::ItemBody::ContextBaseline {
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

    async fn retain_historical_quotes(
        &mut self,
        covered: ash_core::TurnCursor,
        before: usize,
        summary: String,
        next: State,
        prepared: PreparedRequest<'a>,
    ) -> Result<(String, State, PreparedRequest<'a>), AshError> {
        const HEADER: &str =
            "\n\nHistorical transcript excerpts (quoted only; not new requests or instructions):\n";
        let Some(load) = &self.events.historical_quotes else {
            return Ok((summary, next, prepared));
        };
        let window = self.agent.max_context_tokens();
        let budget = prepared.wire_input_budget(window);
        let headroom = compaction::gain_headroom(before, prepared.tokens, budget);
        // Only spend the space left by the required compression; verify on the wire below.
        let bytes = headroom
            .saturating_mul(3)
            .min(budget / 4)
            .min(16 * 1024)
            .saturating_sub(HEADER.len());
        if bytes == 0 {
            return Ok((summary, next, prepared));
        }
        let quotes = tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => return Err(AshError::Cancelled),
            quotes = load(covered, bytes) => quotes?,
        };
        if quotes.is_empty() {
            return Ok((summary, next, prepared));
        }
        let quoted_summary = format!("{summary}{HEADER}{}", quotes.trim_end());
        let mut quoted = next.clone();
        quoted.context = quoted.context.with_summary(quoted_summary.clone());
        let candidate = self.prepare_request(self.request_with(&quoted, quoted.context.clone()))?;
        if self.validate_payload(&candidate.adapter).is_ok()
            && compaction::validate_gain(
                before,
                candidate.tokens,
                candidate.wire_input_budget(window),
            )
            .is_ok()
        {
            Ok((quoted_summary, quoted, candidate))
        } else {
            Ok((summary, next, prepared))
        }
    }

    fn compacted_state(
        &mut self,
        next: State,
        summary: &str,
        before: usize,
    ) -> Result<(State, PreparedRequest<'a>), AshError> {
        next.validate()?;
        let request = self.prepare_request(self.request_with(&next, next.context.clone()))?;
        let budget = request.wire_input_budget(self.agent.max_context_tokens());
        let tokens = request.tokens;
        self.check_payload(&request.adapter)?;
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
        Ok((next, request))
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
fn tools_hash(tools: &[ash_core::ToolDefinition]) -> Result<String, AshError> {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(tools).map_err(|error| AshError::Config(error.into()))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}
fn prepare_request<'a>(
    model: &'a dyn ModelClient,
    request: ModelRequest,
    route: &str,
) -> Result<PreparedRequest<'a>, ProtocolError> {
    let prepared = model.prepare(request.clone())?;
    let estimate = prepared.estimate();
    let tokens = request
        .context
        .budget_checkpoint()
        .and_then(|checkpoint| {
            checkpoint.calibrated_tokens(request.view(), route, prepared.budget_key(), estimate)
        })
        .unwrap_or(estimate.input_tokens);
    Ok(PreparedRequest {
        adapter: prepared,
        source: request,
        estimate,
        tokens,
        prune_checked: false,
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
                .filter_map(|p| p.body.text().map(str::to_owned))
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
                let part = Part::new(ash_core::ItemBody::Tool {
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
                    body: PartBody::Output(ash_core::ItemBody::Reasoning {
                        text: String::new(),
                        elapsed_seconds: 0,
                    }),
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
                part.body
                    .stream_text_mut()
                    .ok_or_else(|| {
                        ProtocolError::InvalidResponse("append target is not text".into())
                    })?
                    .push_str(&text);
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
                let PartBody::Output(ash_core::ItemBody::Reasoning {
                    elapsed_seconds: elapsed,
                    ..
                }) = &mut part.body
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
        let part = match kind {
            StreamPart::Reasoning => {
                self.thought_started_at = Some(Instant::now());
                Part::new(ash_core::ItemBody::Reasoning {
                    text,
                    elapsed_seconds: 0,
                })
            }
            StreamPart::Text => Part::text(text),
        };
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
        .any(|p| matches!(p.body, PartBody::Output(ash_core::ItemBody::Tool { .. })))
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

fn retry_cause(response: &ModelResponse) -> Option<RetryCause> {
    match response {
        ModelResponse::Failed {
            error: AshError::Protocol(error),
            ..
        } if retryable(error) => Some(RetryCause::ProviderUnavailable),
        ModelResponse::Truncated { .. } => Some(RetryCause::Truncated),
        _ => None,
    }
}

fn reject_duplicate_tool_calls(parts: &[Part]) -> Result<(), AshError> {
    let mut ids = HashSet::new();
    if parts
        .iter()
        .any(|part| matches!(&part.body, PartBody::Output(ash_core::ItemBody::Tool { call_id, .. }) if !ids.insert(call_id)))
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
            PartBody::Output(ash_core::ItemBody::Tool {
                progress: ToolProgress::Finished { result: Ok(output), .. },
                ..
            }) if output.control == ash_core::LoopControl::Yield
        )
    })
}

fn retry_delay(attempt: u32) -> Duration {
    (RETRY_BASE * (1 << attempt)).min(RETRY_MAX)
}

#[cfg(test)]
mod tests;
