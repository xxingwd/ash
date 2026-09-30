use std::{
    collections::VecDeque,
    sync::{Arc, RwLock},
};

use ash_core::{
    AshError, CancellationToken, ContextUsage, Conversation, Input, SessionError, SessionEvent,
    SessionId, SessionIdentity, SessionPhase, SessionSnapshot, SessionStats, Step, Turn,
    TurnActivity, TurnId, TurnResult,
};
use tokio::sync::{broadcast, mpsc, oneshot, OwnedSemaphorePermit, Semaphore};
use tokio_stream::wrappers::BroadcastStream;

use crate::{
    context::estimate_request_tokens,
    engine::{compact, run_turn, EngineOutcome, StepCommitter, TurnChannels},
    jsonl::{JsonlSessionStore, OpenedSession, SessionWriter, TurnStart},
    Agent, AgentConfig, Runtime,
};

const EMPTY_INPUT_ERROR: &str = "session input cannot be empty";
const MAX_PENDING_TURNS: usize = 64;

#[derive(Clone)]
pub struct Session {
    snapshot: Arc<RwLock<Arc<SessionSnapshot>>>,
    identity: SessionIdentity,
    commands: mpsc::Sender<Command>,
    // Keep subscription access without keeping the actor's producer alive.
    events: Arc<broadcast::Receiver<SessionEvent>>,
    capacity: Arc<Semaphore>,
}

pub struct TurnHandle {
    started: Option<oneshot::Receiver<()>>,
    id: TurnId,
    cancellation: CancellationToken,
    completion: oneshot::Receiver<Result<Arc<Turn>, AshError>>,
}

pub struct ForkedSession {
    pub session: Session,
    pub input: Input,
}

struct QueuedTurn {
    started: oneshot::Sender<()>,
    id: TurnId,
    input: Input,
    cancellation: CancellationToken,
    completion: oneshot::Sender<Result<Arc<Turn>, AshError>>,
    _permit: OwnedSemaphorePermit,
}

enum Command {
    Close(oneshot::Sender<Result<(), AshError>>),
    Cancel(oneshot::Sender<Result<(), AshError>>),
    Configuration(oneshot::Sender<Result<AgentConfig, AshError>>),
    SetModel {
        model: ash_core::ModelId,
        context_window: usize,
        reply: oneshot::Sender<Result<(), AshError>>,
    },
    Submit(QueuedTurn),
    History(oneshot::Sender<Result<(Conversation, Arc<SessionSnapshot>), AshError>>),
    Undo(oneshot::Sender<Result<Option<ForkedSession>, AshError>>),
    Fork {
        turn_id: TurnId,
        reply: oneshot::Sender<Result<Option<ForkedSession>, AshError>>,
    },
    Compact {
        cancellation: CancellationToken,
        reply: oneshot::Sender<Result<bool, AshError>>,
    },
}

impl Session {
    pub(crate) fn spawn(state: SessionActorState) -> Self {
        let identity = state.identity;
        state.publish_statistics();
        let snapshot = Arc::clone(&state.snapshot);
        let actor_snapshot = Arc::clone(&snapshot);
        let (commands, command_rx) = mpsc::channel(64);
        let (actor_events, events) = broadcast::channel(256);
        let capacity = Arc::new(Semaphore::new(MAX_PENDING_TURNS));
        let actor_capacity = Arc::clone(&capacity);
        tokio::spawn(async move {
            if let Err(panic) = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(
                run_session(state, command_rx, &actor_events),
            ))
            .await
            {
                tracing::error!(
                    session_id = %identity.id(),
                    message = %panic_payload(panic.as_ref()),
                    "session actor panicked"
                );
            }
            let mut snapshot = actor_snapshot
                .write()
                .unwrap_or_else(|error| error.into_inner());
            let snapshot = Arc::make_mut(&mut snapshot);
            snapshot.phase = SessionPhase::Closed;
            snapshot.queued_turns = 0;
            actor_capacity.close();
        });
        Self {
            snapshot,
            identity,
            commands,
            events: Arc::new(events),
            capacity,
        }
    }

    /// Read the latest actor state without waiting for execution or persistence.
    #[must_use]
    pub fn snapshot(&self) -> Arc<SessionSnapshot> {
        Arc::clone(
            &self
                .snapshot
                .read()
                .unwrap_or_else(|error| error.into_inner()),
        )
    }

    #[must_use]
    pub const fn id(&self) -> SessionId {
        self.identity.id()
    }

    #[must_use]
    pub const fn identity(&self) -> SessionIdentity {
        self.identity
    }

    #[must_use]
    pub fn events(&self) -> BroadcastStream<SessionEvent> {
        BroadcastStream::new(self.events.resubscribe())
    }

    /// Cancel the executing turn; queued turns retain their own cancellation tokens.
    pub async fn cancel(&self) -> Result<(), AshError> {
        self.ask(Command::Cancel).await
    }

    /// Close an idle session and release its writer before returning.
    pub async fn close(&self) -> Result<(), AshError> {
        self.ask(Command::Close).await
    }

    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.commands.is_closed()
    }

    pub async fn submit(&self, input: impl Into<Input>) -> Result<TurnHandle, AshError> {
        let input = input.into();
        ensure_nonempty(&input)?;
        let permit = Arc::clone(&self.capacity)
            .acquire_owned()
            .await
            .map_err(|_| closed())?;
        let (command, handle) = self.prepare_submission(input, permit);
        self.commands.send(command).await.map_err(|_| closed())?;
        Ok(handle)
    }

    pub fn try_submit(&self, input: impl Into<Input>) -> Result<TurnHandle, AshError> {
        let input = input.into();
        ensure_nonempty(&input)?;
        let permit =
            Arc::clone(&self.capacity)
                .try_acquire_owned()
                .map_err(|error| match error {
                    tokio::sync::TryAcquireError::NoPermits => SessionError::QueueFull,
                    tokio::sync::TryAcquireError::Closed => SessionError::Closed,
                })?;
        let (command, handle) = self.prepare_submission(input, permit);
        self.commands
            .try_send(command)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => SessionError::QueueFull,
                mpsc::error::TrySendError::Closed(_) => SessionError::Closed,
            })?;
        Ok(handle)
    }

    /// Change subsequent requests without replacing conversation or tool state.
    pub async fn set_model(
        &self,
        model: ash_core::ModelId,
        context_window: usize,
    ) -> Result<(), AshError> {
        self.ask(|reply| Command::SetModel {
            model,
            context_window,
            reply,
        })
        .await
    }

    pub async fn configuration(&self) -> Result<AgentConfig, AshError> {
        self.ask(Command::Configuration).await
    }

    /// Read committed history, including while a turn is executing.
    pub async fn conversation(&self) -> Result<Conversation, AshError> {
        self.history().await.map(|(conversation, _)| conversation)
    }

    /// Read committed history and execution state at the same actor boundary.
    pub async fn history(&self) -> Result<(Conversation, Arc<SessionSnapshot>), AshError> {
        self.ask(Command::History).await
    }

    pub async fn undo(&self) -> Result<Option<ForkedSession>, AshError> {
        self.ask(Command::Undo).await
    }

    pub async fn fork_at(&self, turn_id: TurnId) -> Result<Option<ForkedSession>, AshError> {
        self.ask(|reply| Command::Fork { turn_id, reply }).await
    }

    pub async fn compact(&self) -> Result<bool, AshError> {
        self.compact_with_cancellation(CancellationToken::new())
            .await
    }

    pub async fn compact_with_cancellation(
        &self,
        cancellation: CancellationToken,
    ) -> Result<bool, AshError> {
        self.ask(|reply| Command::Compact {
            cancellation,
            reply,
        })
        .await
    }

    async fn ask<T>(
        &self,
        command: impl FnOnce(oneshot::Sender<Result<T, AshError>>) -> Command,
    ) -> Result<T, AshError> {
        let (reply, result) = oneshot::channel();
        self.commands
            .send(command(reply))
            .await
            .map_err(|_| closed())?;
        result.await.map_err(|_| closed())?
    }

    fn prepare_submission(
        &self,
        input: Input,
        permit: OwnedSemaphorePermit,
    ) -> (Command, TurnHandle) {
        let id = TurnId::new();
        let cancellation = CancellationToken::new();
        let (completion_tx, completion) = oneshot::channel();
        let (started_tx, started) = oneshot::channel();
        (
            Command::Submit(QueuedTurn {
                started: started_tx,
                id,
                input,
                cancellation: cancellation.clone(),
                completion: completion_tx,
                _permit: permit,
            }),
            TurnHandle {
                started: Some(started),
                id,
                cancellation,
                completion,
            },
        )
    }
}

impl TurnHandle {
    pub async fn wait_started(&mut self) -> Result<(), AshError> {
        if let Some(started) = self.started.take() {
            started.await.map_err(|_| closed())?;
        }
        Ok(())
    }
    #[must_use]
    pub const fn id(&self) -> TurnId {
        self.id
    }

    #[must_use]
    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    pub async fn wait(self) -> Result<Arc<Turn>, AshError> {
        self.completion.await.map_err(|_| closed())?
    }
}

async fn run_session(
    mut state: SessionActorState,
    mut commands: mpsc::Receiver<Command>,
    events: &broadcast::Sender<SessionEvent>,
) {
    let mut queue = VecDeque::new();
    loop {
        if let Some(turn) = queue.pop_front() {
            state.update_snapshot(|snapshot| snapshot.queued_turns = queue.len());
            run_queued_turn(&mut state, turn, &mut queue, &mut commands, events).await;
            continue;
        }
        let Some(command) = commands.recv().await else {
            break;
        };
        if let Command::Close(reply) = command {
            state.update_snapshot(|snapshot| snapshot.phase = SessionPhase::Closing);
            state.writer.take();
            state.update_snapshot(|snapshot| snapshot.phase = SessionPhase::Closed);
            drop(state);
            let _ = reply.send(Ok(()));
            return;
        }
        dispatch(command, &mut state, &mut queue, None).await;
    }
}

async fn run_queued_turn(
    state: &mut SessionActorState,
    queued: QueuedTurn,
    queue: &mut VecDeque<QueuedTurn>,
    commands: &mut mpsc::Receiver<Command>,
    events: &broadcast::Sender<SessionEvent>,
) {
    let QueuedTurn {
        started,
        id,
        input,
        cancellation,
        completion,
        _permit,
    } = queued;
    state.update_snapshot(|snapshot| {
        if snapshot.title.is_none() {
            snapshot.title = Some(crate::jsonl::input_title(&input));
        }
    });
    state.emit(events, SessionEvent::Started(id));
    let _ = started.send(());
    let (live_tx, mut live_rx) = mpsc::channel(64);
    let (committer, mut commits) = StepCommitter::channel();
    let model = state.runtime.model_handle();
    let agent = state.agent.clone();
    let conversation = state.conversation.clone();
    let execution = run_turn(
        model.as_ref(),
        &agent,
        &conversation,
        id,
        input.clone(),
        TurnChannels::new(live_tx, committer),
        ash_core::ToolContext {
            identity: state.identity,
            cancellation: cancellation.clone(),
            deadline: None,
        },
    );
    tokio::pin!(execution);
    let mut committed_steps = 0;
    let mut commit_error = None;
    let outcome = loop {
        tokio::select! {
            biased;
            outcome = &mut execution => break outcome,
            () = cancellation.cancelled(), if matches!(state.snapshot().phase, SessionPhase::Running { .. }) => {
                state.mark_cancelling();
            }
            commit = commits.recv(), if commit_error.is_none() => {
                let Some(commit) = commit else {
                    continue;
                };
                while let Ok(event) = live_rx.try_recv() {
                    state.emit(events, event);
                }
                let start = (committed_steps == 0).then(|| TurnStart {
                    id,
                    input: input.clone(),
                });
                match state
                    .commit_step(start, Arc::clone(&commit.step))
                    .await
                {
                    Ok(agent) => {
                        state.emit(
                            events,
                            SessionEvent::StepCommitted {
                                turn_id: id,
                                index: committed_steps,
                                step: commit.step,
                            },
                        );
                        committed_steps += 1;
                        let _ = commit.reply.send(Ok(agent));
                    }
                    Err(error) => {
                        commit_error = Some(error.to_string());
                        let _ = commit.reply.send(Err(error));
                    }
                }
            }
            event = live_rx.recv() => {
                if let Some(event) = event {
                    state.emit(events, event);
                }
            }
            command = commands.recv() => {
                let Some(command) = command else {
                    cancellation.cancel();
                    continue;
                };
                dispatch(command, state, queue, Some(&cancellation)).await;
            }
        }
    };
    while let Ok(event) = live_rx.try_recv() {
        state.emit(events, event);
    }
    while let Ok(command) = commands.try_recv() {
        dispatch(command, state, queue, Some(&cancellation)).await;
    }

    let discard = matches!(outcome.turn.result, TurnResult::Cancelled)
        && !outcome.turn.has_tools()
        && queue.is_empty();
    let result = if let Some(error) = commit_error {
        state.emit(
            events,
            SessionEvent::Discarded {
                turn_id: id,
                error: Some(error.clone()),
            },
        );
        Err(outcome.error.unwrap_or_else(|| AshError::Config(error)))
    } else if discard {
        state.emit(
            events,
            SessionEvent::Discarded {
                turn_id: id,
                error: None,
            },
        );
        Err(AshError::Cancelled)
    } else {
        commit_outcome(state, outcome, committed_steps > 0, events).await
    };
    let _ = completion.send(result);
}

async fn commit_outcome(
    state: &mut SessionActorState,
    outcome: EngineOutcome,
    start_written: bool,
    events: &broadcast::Sender<SessionEvent>,
) -> Result<Arc<Turn>, AshError> {
    let turn = Arc::clone(&outcome.turn);
    let summary = outcome.summary;
    if let Err(error) = state
        .commit_turn(Arc::clone(&turn), summary.clone(), start_written)
        .await
    {
        state.emit(
            events,
            SessionEvent::Discarded {
                turn_id: turn.id,
                error: Some(error.to_string()),
            },
        );
        return Err(error);
    }
    state.emit(
        events,
        SessionEvent::Finished {
            turn: Arc::clone(&turn),
            summary,
        },
    );
    match outcome.error {
        Some(error) => Err(error),
        None => Ok(turn),
    }
}

async fn dispatch(
    command: Command,
    state: &mut SessionActorState,
    queue: &mut VecDeque<QueuedTurn>,
    cancellation: Option<&CancellationToken>,
) {
    let busy = cancellation.is_some();
    match command {
        Command::Close(reply) => reject_busy(reply),
        Command::Cancel(reply) => {
            if let Some(cancellation) = cancellation {
                cancellation.cancel();
                state.mark_cancelling();
            }
            let _ = reply.send(Ok(()));
        }
        Command::Configuration(reply) => {
            let _ = reply.send(Ok(state.agent.config()));
        }
        Command::SetModel { reply, .. } if busy || !queue.is_empty() => reject_busy(reply),
        Command::SetModel {
            model,
            context_window,
            reply,
        } => {
            let result = if context_window == 0 || model.as_str().trim().is_empty() {
                Err(AshError::Config(
                    "model and positive context window are required".into(),
                ))
            } else {
                state.set_model(model, context_window).await
            };
            let _ = reply.send(result);
        }
        Command::Undo(reply) | Command::Fork { reply, .. } if busy => reject_busy(reply),
        Command::Compact { reply, .. } if busy => reject_busy(reply),
        Command::Submit(turn) => {
            queue.push_back(turn);
            state.update_snapshot(|snapshot| snapshot.queued_turns = queue.len());
        }
        Command::History(reply) => {
            let _ = reply.send(Ok((state.conversation.clone(), state.snapshot())));
        }
        Command::Undo(reply) => {
            let result = state.undo().await.map(|fork| {
                fork.map(|(state, input)| ForkedSession {
                    session: Session::spawn(state),
                    input,
                })
            });
            let _ = reply.send(result);
        }
        Command::Fork { turn_id, reply } => {
            let result = state.fork_at(turn_id).await.map(|fork| {
                fork.map(|(state, input)| ForkedSession {
                    session: Session::spawn(state),
                    input,
                })
            });
            let _ = reply.send(result);
        }
        Command::Compact {
            cancellation,
            mut reply,
        } => {
            state.update_snapshot(|snapshot| snapshot.phase = SessionPhase::Compacting);
            let result = {
                let operation = state.compact(&cancellation);
                tokio::pin!(operation);
                tokio::select! {
                    biased;
                    () = reply.closed() => {
                        cancellation.cancel();
                        operation.await
                    }
                    result = &mut operation => result,
                }
            };
            state.update_snapshot(|snapshot| snapshot.phase = SessionPhase::Idle);
            let _ = reply.send(result);
        }
    }
}

fn reject_busy<T>(reply: oneshot::Sender<Result<T, AshError>>) {
    let _ = reply.send(Err(SessionError::Busy.into()));
}

fn publish(events: &broadcast::Sender<SessionEvent>, event: SessionEvent) {
    match &event {
        SessionEvent::Started(turn_id) => tracing::info!(%turn_id, "turn started"),
        SessionEvent::Retrying { turn_id } => tracing::info!(%turn_id, "model response retrying"),
        SessionEvent::Text { turn_id, text } => {
            tracing::debug!(%turn_id, chars = text.len(), "text streamed")
        }
        SessionEvent::Thought { turn_id, text } => {
            tracing::debug!(%turn_id, chars = text.len(), "thought streamed")
        }
        SessionEvent::Activity { turn_id, activity } => tracing::debug!(
            %turn_id,
            input_tokens = activity.stats.input_tokens,
            output_tokens = activity.stats.output_tokens,
            generation_ms = activity.stats.generation_ms,
            completed_tool_calls = activity.completed_tool_calls,
            "turn activity"
        ),
        SessionEvent::Context {
            turn_id,
            tokens,
            limit,
        } => tracing::debug!(%turn_id, tokens, limit, "context estimated"),
        SessionEvent::ToolStarted {
            turn_id, id, name, ..
        } => {
            tracing::info!(%turn_id, %id, tool = %name, "tool started")
        }
        SessionEvent::ToolFinished {
            turn_id,
            id,
            result,
        } => match result {
            Ok(output) => tracing::info!(%turn_id, %id, chars = output.len(), "tool finished"),
            Err(_) => tracing::warn!(%turn_id, %id, "tool failed"),
        },
        SessionEvent::StepCommitted {
            turn_id,
            index,
            step,
        } => tracing::info!(
            %turn_id,
            index,
            items = step.items.len(),
            "turn step committed"
        ),
        SessionEvent::Finished { turn, summary } => tracing::info!(
            turn_id = %turn.id,
            tools = turn.completed_tool_calls(),
            result = turn_result_label(&turn.result),
            compacted = summary.is_some(),
            "turn finished"
        ),
        SessionEvent::Discarded { turn_id, error } if error.is_some() => {
            tracing::warn!(%turn_id, "turn discarded with an error")
        }
        SessionEvent::Discarded { turn_id, .. } => tracing::info!(%turn_id, "turn discarded"),
    }
    let _ = events.send(event);
}

fn turn_result_label(result: &TurnResult) -> &'static str {
    match result {
        TurnResult::Stopped(_) => "stopped",
        TurnResult::Cancelled => "cancelled",
        TurnResult::Truncated => "truncated",
        TurnResult::Failed(_) => "failed",
    }
}

pub(crate) struct SessionActorState {
    snapshot: Arc<RwLock<Arc<SessionSnapshot>>>,
    identity: SessionIdentity,
    agent: Agent,
    runtime: Runtime,
    conversation: Conversation,
    store: Arc<JsonlSessionStore>,
    writer: Option<SessionWriter>,
}

impl SessionActorState {
    fn snapshot(&self) -> Arc<SessionSnapshot> {
        Arc::clone(
            &self
                .snapshot
                .read()
                .unwrap_or_else(|error| error.into_inner()),
        )
    }

    fn update_snapshot(&self, update: impl FnOnce(&mut SessionSnapshot)) {
        let mut snapshot = self
            .snapshot
            .write()
            .unwrap_or_else(|error| error.into_inner());
        update(Arc::make_mut(&mut snapshot));
    }

    fn publish_statistics(&self) {
        let stats = self.conversation.stats();
        let last_turn = self.conversation.turns().last().map(|turn| turn.id);
        self.update_snapshot(|snapshot| {
            snapshot.stats = stats;
            snapshot.last_turn = last_turn;
        });
    }

    fn mark_cancelling(&self) {
        self.update_snapshot(|snapshot| {
            if let SessionPhase::Running { turn_id, activity } = snapshot.phase {
                snapshot.phase = SessionPhase::Cancelling { turn_id, activity };
            }
        });
    }

    fn emit(&self, events: &broadcast::Sender<SessionEvent>, event: SessionEvent) {
        match &event {
            SessionEvent::Started(turn_id) => self.update_snapshot(|snapshot| {
                snapshot.phase = SessionPhase::Running {
                    turn_id: *turn_id,
                    activity: TurnActivity::default(),
                };
            }),
            SessionEvent::Activity { turn_id, activity } => {
                self.update_snapshot(|snapshot| match &mut snapshot.phase {
                    SessionPhase::Running {
                        turn_id: current,
                        activity: value,
                    }
                    | SessionPhase::Cancelling {
                        turn_id: current,
                        activity: value,
                    } if current == turn_id => *value = *activity,
                    _ => {}
                })
            }
            SessionEvent::Context { tokens, limit, .. } => self.update_snapshot(|snapshot| {
                snapshot.context = Some(ContextUsage {
                    tokens: *tokens,
                    limit: *limit,
                });
            }),
            SessionEvent::Finished { .. } | SessionEvent::Discarded { .. } => {
                let stats = self.conversation.stats();
                let last_turn = self.conversation.turns().last().map(|turn| turn.id);
                self.update_snapshot(|snapshot| {
                    snapshot.stats = stats;
                    snapshot.last_turn = last_turn;
                    snapshot.phase = SessionPhase::Idle;
                });
            }
            _ => {}
        }
        publish(events, event);
    }

    #[cfg(test)]
    pub(crate) fn new(agent: Agent, runtime: Runtime) -> Self {
        Self::with_identity(agent, runtime, SessionIdentity::root(SessionId::new()))
    }

    pub(crate) fn with_identity(agent: Agent, runtime: Runtime, identity: SessionIdentity) -> Self {
        let store = runtime.session_store_handle();
        Self {
            identity,
            agent,
            runtime,
            conversation: Conversation::new(),
            snapshot: Arc::new(RwLock::new(Arc::new(SessionSnapshot {
                identity,
                title: None,
                stats: SessionStats::default(),
                last_turn: None,
                queued_turns: 0,
                phase: SessionPhase::Idle,
                context: None,
            }))),
            store,
            writer: None,
        }
    }

    pub(crate) fn restore(runtime: Runtime, opened: OpenedSession) -> Result<Self, AshError> {
        let agent = runtime.initialize(&opened.session.config, opened.session.identity)?;
        let mut state = Self::with_identity(agent, runtime, opened.session.identity);
        state.update_snapshot(|snapshot| snapshot.title = Some(opened.session.title));
        state.conversation = opened.session.conversation;
        state.writer = Some(opened.writer);
        Ok(state)
    }

    pub(crate) async fn initialize(&mut self, title: &Input) -> Result<(), AshError> {
        self.update_snapshot(|snapshot| snapshot.title = Some(crate::jsonl::input_title(title)));
        self.writer().initialize(title).await
    }

    async fn set_model(&mut self, model: ash_core::ModelId, limit: usize) -> Result<(), AshError> {
        let candidate = self
            .agent
            .clone()
            .with_model(model)
            .with_max_context_tokens(limit);
        self.writer().configure(candidate.config()).await?;
        self.agent = candidate;
        self.update_snapshot(|snapshot| {
            if let Some(context) = &mut snapshot.context {
                context.limit = limit as u64;
            }
        });
        Ok(())
    }

    async fn commit_turn(
        &mut self,
        turn: Arc<Turn>,
        summary: Option<String>,
        start_written: bool,
    ) -> Result<(), AshError> {
        let writer = self.writer();
        writer
            .finish_turn(
                (!start_written).then(|| TurnStart {
                    id: turn.id,
                    input: turn.input.clone(),
                }),
                turn.result.clone(),
                turn.stats,
                summary.clone(),
            )
            .await?;
        self.conversation.push(turn, summary);
        Ok(())
    }

    async fn commit_step(
        &mut self,
        start: Option<TurnStart>,
        step: Arc<Step>,
    ) -> Result<Agent, AshError> {
        let mut candidate = self.agent.clone();
        candidate.apply_step(&step)?;
        self.writer().commit_step(start, step).await?;
        self.agent = candidate;
        Ok(self.agent.clone())
    }

    async fn compact(&mut self, cancellation: &CancellationToken) -> Result<bool, AshError> {
        if cancellation.is_cancelled() {
            return Err(AshError::Cancelled);
        }
        let tools = self.agent.tool_definitions();
        let before = estimate_request_tokens(
            self.agent.system_prompt().as_deref(),
            &self.conversation.context(),
            &tools,
        );
        let Some((summary, stats)) = compact(
            self.runtime.model(),
            &self.agent,
            &self.conversation,
            self.identity.root_id(),
            cancellation,
        )
        .await?
        else {
            return Ok(false);
        };
        let after = estimate_request_tokens(
            self.agent.system_prompt().as_deref(),
            &self.conversation.context_with_summary(&summary),
            &tools,
        );
        if after >= before {
            self.writer().record_usage(stats).await?;
            self.conversation.record_usage(stats);
            self.publish_statistics();
            return Ok(false);
        }
        let archived_stats = self.conversation.stats().saturating_add(SessionStats {
            usage: stats,
            ..SessionStats::ZERO
        });
        self.writer()
            .checkpoint_with_usage(summary.clone(), stats, archived_stats)
            .await?;
        self.conversation.record_usage(stats);
        self.conversation.compact(summary);
        self.publish_statistics();
        Ok(true)
    }

    async fn undo(&self) -> Result<Option<(Self, Input)>, AshError> {
        if !self.identity.is_root() {
            return Err(SessionError::ChildSession.into());
        }
        let Some(last) = self.conversation.turns().last() else {
            return Ok(None);
        };
        self.fork_at(last.id).await
    }

    async fn fork_at(&self, turn_id: TurnId) -> Result<Option<(Self, Input)>, AshError> {
        if !self.identity.is_root() {
            return Err(SessionError::ChildSession.into());
        }
        let Some((conversation, input)) = self.conversation.before(turn_id) else {
            return Ok(None);
        };
        let identity = SessionIdentity::root(SessionId::new());
        let agent = self.runtime.initialize(&self.agent.config(), identity)?;
        let mut state = Self::with_identity(agent, self.runtime.clone(), identity);
        if conversation.summary().is_some() || !conversation.turns().is_empty() {
            let title_input = conversation
                .turns()
                .first()
                .map_or(&input, |turn| &turn.input);
            state.update_snapshot(|snapshot| {
                snapshot.title = Some(crate::jsonl::input_title(title_input))
            });
            state.writer().seed(&conversation, title_input).await?;
        }
        state.conversation = conversation;
        Ok(Some((state, input)))
    }

    fn writer(&mut self) -> &mut SessionWriter {
        let title = self.snapshot().title.clone();
        self.writer.get_or_insert_with(|| {
            self.store
                .new_writer(self.identity, self.agent.config(), title)
        })
    }
}

fn ensure_nonempty(input: &Input) -> Result<(), AshError> {
    if input.is_empty() {
        return Err(AshError::Config(EMPTY_INPUT_ERROR.to_string()));
    }
    Ok(())
}

const fn closed() -> AshError {
    AshError::Session(SessionError::Closed)
}

fn panic_payload(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|message| (*message).to_string())
        .or_else(|| panic.downcast_ref::<String>().map(ToString::to_string))
        .unwrap_or_else(|| "non-string panic payload".to_string())
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Mutex as StdMutex,
        },
    };

    use ash_core::{
        define_tool, ModelEvent, ModelId, ModelRequest, ModelStream, ProtocolError, StopReason,
        TurnStats,
    };
    use futures::StreamExt;
    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn switching_models_preserves_history_and_changes_subsequent_requests() {
        struct Capture(StdMutex<Vec<ModelRequest>>);
        impl ash_core::ModelClient for Capture {
            fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
                self.0.lock().unwrap().push(request);
                Ok(Box::pin(futures::stream::iter([
                    Ok(ModelEvent::Text("ok".into())),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ])))
            }
        }
        let directory = TempDir::new().unwrap();
        let client = Arc::new(Capture(StdMutex::new(Vec::new())));
        let runtime = runtime(client.clone(), &directory);
        let session = runtime.start(&agent().config()).unwrap();
        let original_id = session.id();
        let mut events = session.events();
        session.submit("first").await.unwrap().wait().await.unwrap();
        session
            .set_model(ModelId::new("gateway/second"), 32000)
            .await
            .unwrap();
        let second = session
            .submit("second")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(session.id(), original_id);
        assert_eq!(session.conversation().await.unwrap().turns().len(), 2);
        let mut limits = Vec::new();
        while let Some(Ok(event)) = events.next().await {
            match event {
                SessionEvent::Context { limit, .. } => limits.push(limit),
                SessionEvent::Finished { turn, .. } if turn.id == second.id => break,
                _ => {}
            }
        }
        assert_eq!(limits, [1_000_000, 32000]);
        session.close().await.unwrap();
        let resumed = runtime.resume(original_id).await.unwrap().unwrap();
        assert_eq!(
            resumed.configuration().await.unwrap().max_context_tokens,
            32000
        );
        resumed
            .submit("after resume")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        let requests = client.0.lock().unwrap();
        assert_eq!(requests[2].model.as_str(), "gateway/second");
        assert_eq!(requests[0].model.as_str(), "test-model");
        assert_eq!(requests[1].model.as_str(), "gateway/second");
        assert_eq!(requests[0].session_id, Some(original_id));
        assert_eq!(requests[1].session_id, Some(original_id));
        assert_eq!(requests[1].context.turns().len(), 1);
    }

    #[tokio::test]
    async fn switching_models_rejects_busy_sessions_and_invalid_limits() {
        let directory = TempDir::new().unwrap();
        let runtime = runtime(Arc::new(PendingModel), &directory);
        let session = runtime.start(&agent().config()).unwrap();
        assert!(session.set_model(ModelId::new("new"), 0).await.is_err());
        let mut turn = session.submit("pending").await.unwrap();
        turn.wait_started().await.unwrap();
        assert!(matches!(
            session.set_model(ModelId::new("new"), 32000).await,
            Err(AshError::Session(SessionError::Busy))
        ));
        turn.cancellation_token().cancel();
        let _ = turn.wait().await;
        session.set_model(ModelId::new("new"), 32000).await.unwrap();
    }

    #[tokio::test]
    async fn failed_step_commit_does_not_install_capabilities() {
        for invalid_tool in [false, true] {
            let directory = TempDir::new().unwrap();
            let path = directory.path().join("sessions");
            if !invalid_tool {
                std::fs::write(&path, "not a directory").unwrap();
            }
            let write = define_tool("write", "write", |_, ()| async { Ok("written") }).unwrap();
            let agent = Agent::new(ModelId::new("test"), vec![write])
                .with_profile(
                    crate::Profile::parse("empty", "---\ndescription: empty\ntools: ''\n---\nrole")
                        .unwrap(),
                )
                .unwrap();
            let runtime = Runtime::new(Arc::new(PendingModel), &path, initialize);
            let mut state = SessionActorState::new(agent, runtime);
            let additions = if invalid_tool {
                vec!["write".into(), "unknown".into()]
            } else {
                vec!["write".into()]
            };
            let step = Arc::new(Step {
                items: vec![ash_core::Item::ToolCall(ash_core::ToolCall {
                    id: ash_core::ToolCallId::new(),
                    name: "activate".into(),
                    arguments: serde_json::json!({}),
                    result: Ok(ash_core::ToolOutput {
                        installed_tools: additions,
                        ..Default::default()
                    }),
                })],
            });
            assert!(state
                .commit_step(
                    Some(TurnStart {
                        id: TurnId::new(),
                        input: "activate".into()
                    }),
                    step
                )
                .await
                .is_err());
            assert!(state.agent.tools().is_empty());
            assert!(!path.join(format!("{}.jsonl", state.identity.id())).exists());
        }
    }

    #[tokio::test]
    async fn resume_and_fork_reload_skills_on_demand() {
        struct Capture(StdMutex<Vec<ModelRequest>>);
        impl ash_core::ModelClient for Capture {
            fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
                let mut requests = self.0.lock().unwrap();
                let first = !request.tools.iter().any(|tool| tool.name == "write");
                assert!(requests.len() < 10, "skill failed to enable its tool");
                requests.push(request);
                let events = if first {
                    vec![
                        ModelEvent::ToolCall {
                            id: ash_core::ToolCallId::from_provider("load"),
                            name: "skill".into(),
                            arguments: serde_json::json!({"name": "extension"}).to_string(),
                        },
                        ModelEvent::Stop(StopReason::EndTurn),
                    ]
                } else {
                    vec![
                        ModelEvent::Text("done".into()),
                        ModelEvent::Stop(StopReason::EndTurn),
                    ]
                };
                Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
            }
        }

        let directory = TempDir::new().unwrap();
        let skill_dir = directory.path().join("extension");
        std::fs::create_dir_all(&skill_dir).unwrap();
        let skill_path = skill_dir.join("SKILL.md");
        let skill_text =
            "---\nname: extension\ndescription: extension\ntools: [write]\n---\nUse write.";
        std::fs::write(&skill_path, skill_text).unwrap();
        let skill = crate::Skill::from_markdown(&skill_path, skill_text).unwrap();
        let read = define_tool("read", "read", |_, ()| async { Ok("read") }).unwrap();
        let write = define_tool("write", "write", |_, ()| async { Ok("write") }).unwrap();
        let base = Agent::new(ModelId::new("test"), vec![read, write]);
        let config = base
            .clone()
            .with_profile(
                crate::Profile::parse(
                    "review",
                    "---\ndescription: review\ntools: read\n---\nreview",
                )
                .unwrap(),
            )
            .unwrap()
            .config();
        let model = Arc::new(Capture(StdMutex::new(Vec::new())));
        let runtime = runtime(model.clone(), &directory).with_initializer(move |config, _| {
            Ok(crate::install_skills(
                base.clone().configure(config)?,
                vec![skill.clone()],
                None,
            )?)
        });
        let session = runtime.start(&config).unwrap();
        let id = session.id();
        session
            .submit("load skill")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        let second = session
            .submit("second")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        let fork = session.fork_at(second.id).await.unwrap().unwrap().session;
        assert!(fork.conversation().await.unwrap().turns()[0]
            .tool_calls()
            .any(|call| call.name == "skill"));
        fork.submit("fork").await.unwrap().wait().await.unwrap();
        session
            .submit("still loaded")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        session.close().await.unwrap();

        let resumed = runtime.resume(id).await.unwrap().unwrap();
        resumed
            .submit("continue")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        let requests = model.0.lock().unwrap();
        let has_write = requests
            .iter()
            .map(|request| {
                assert!(request.tools.iter().any(|tool| tool.name == "skill"));
                request.tools.iter().any(|tool| tool.name == "write")
            })
            .collect::<Vec<_>>();
        assert_eq!(
            has_write,
            [false, true, true, false, true, true, false, true]
        );
        let config = serde_json::to_value(&config).unwrap();
        assert!(config.get("active_skills").is_none());
        assert!(config.get("tools").is_none());
    }

    #[tokio::test]
    async fn capability_commit_is_session_local_and_restores_the_original_profile() {
        struct InspectModel {
            requests: StdMutex<Vec<ModelRequest>>,
        }
        impl ash_core::ModelClient for InspectModel {
            fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
                let index = self.requests.lock().unwrap().len();
                self.requests.lock().unwrap().push(request);
                let call = |id: &str, name: &str| ModelEvent::ToolCall {
                    id: ash_core::ToolCallId::from_provider(id),
                    name: name.into(),
                    arguments: serde_json::json!({}).to_string(),
                };
                let events = match index {
                    0 => vec![
                        call("activate", "activate"),
                        call("too-soon", "write"),
                        ModelEvent::Stop(StopReason::EndTurn),
                    ],
                    1 => vec![
                        call("allowed", "write"),
                        ModelEvent::Stop(StopReason::EndTurn),
                    ],
                    _ => vec![
                        ModelEvent::Text("done".into()),
                        ModelEvent::Stop(StopReason::EndTurn),
                    ],
                };
                Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
            }
        }
        let directory = TempDir::new().unwrap();
        let model = Arc::new(InspectModel {
            requests: StdMutex::new(Vec::new()),
        });
        let runtime = Runtime::new(model.clone(), directory.path(), initialize);
        let activate = define_tool(
            "activate",
            "activate extra tools",
            |_, _: serde_json::Value| async {
                Ok(ash_core::ToolOutput {
                    text: "activated".into(),
                    installed_tools: vec!["write".into()],
                    ..Default::default()
                })
            },
        )
        .unwrap();
        let write = define_tool("write", "write", |_, _: serde_json::Value| async {
            Ok("written")
        })
        .unwrap();
        let profile = crate::Profile::parse(
            "test",
            "---\ndescription: old role\ntools: activate\n---\noriginal role instructions",
        )
        .unwrap();
        let base = Agent::new(ModelId::new("model"), vec![activate, write])
            .with_profile(profile)
            .unwrap();
        let initial = base.clone();
        let runtime = runtime.with_initializer(move |config, _| initial.clone().configure(config));
        let session = runtime.start(&base.config()).unwrap();
        let id = session.id();
        let turn = session
            .submit("activate")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        let calls = turn.tool_calls().collect::<Vec<_>>();
        assert!(calls[0].result.is_ok());
        assert!(calls[1].result.is_err());
        assert!(calls[2].result.is_ok());
        assert!(!model.requests.lock().unwrap()[0]
            .tools
            .iter()
            .any(|tool| tool.name == "write"));
        assert!(model.requests.lock().unwrap()[1]
            .tools
            .iter()
            .any(|tool| tool.name == "write"));
        let second = runtime.start(&base.config()).unwrap();
        second
            .submit("independent")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert!(!model.requests.lock().unwrap()[3]
            .tools
            .iter()
            .any(|tool| tool.name == "write"));
        session.close().await.unwrap();
        let changed = base
            .with_profile(
                crate::Profile::parse(
                    "test",
                    "---\ndescription: new role\n---\nreplacement role instructions",
                )
                .unwrap(),
            )
            .unwrap();
        let runtime = runtime.with_initializer(move |config, _| changed.clone().configure(config));
        let restored = runtime.resume(id).await.unwrap().unwrap();
        restored
            .submit("resume")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        let requests = model.requests.lock().unwrap();
        let last = requests.last().unwrap();
        assert!(last
            .system
            .as_ref()
            .unwrap()
            .contains("original role instructions"));
        assert!(!last
            .system
            .as_ref()
            .unwrap()
            .contains("replacement role instructions"));
        assert!(!last.tools.iter().any(|tool| tool.name == "write"));
    }

    #[tokio::test]
    async fn first_input_title_survives_later_turns_and_resume() {
        let directory = TempDir::new().unwrap();
        let runtime = runtime(
            Arc::new(MockModel::new([response("one"), response("two")])),
            &directory,
        );
        let session = runtime.start(&agent().config()).unwrap();
        let id = session.id();
        assert_eq!(session.snapshot().title, None);
        session
            .submit("用户首次输入")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        session
            .submit("later input")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(session.snapshot().title.as_deref(), Some("用户首次输入"));
        assert_eq!(
            runtime.list_sessions(None).await.unwrap()[0].title,
            "用户首次输入"
        );
        drop(session);
        tokio::task::yield_now().await;
        let resumed = runtime.resume(id).await.unwrap().unwrap();
        assert_eq!(resumed.snapshot().title.as_deref(), Some("用户首次输入"));
    }

    struct MockModel {
        responses: StdMutex<VecDeque<Vec<ModelEvent>>>,
    }

    impl MockModel {
        fn new(responses: impl IntoIterator<Item = Vec<ModelEvent>>) -> Self {
            Self {
                responses: StdMutex::new(responses.into_iter().collect()),
            }
        }
    }

    impl ash_core::ModelClient for MockModel {
        fn stream(&self, _request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let events = self.responses.lock().unwrap().pop_front().unwrap();
            Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
        }
    }

    struct PendingModel;

    impl ash_core::ModelClient for PendingModel {
        fn stream(&self, _request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            Ok(Box::pin(futures::stream::pending()))
        }
    }

    struct QueueModel {
        calls: AtomicUsize,
        started: tokio::sync::Notify,
    }

    struct StepThenPendingModel {
        calls: AtomicUsize,
    }

    impl ash_core::ModelClient for StepThenPendingModel {
        fn stream(&self, _request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(Box::pin(futures::stream::iter(
                    [
                        ModelEvent::ToolCall {
                            id: ash_core::ToolCallId::from_provider("call"),
                            name: "test".to_string(),
                            arguments: serde_json::json!({}).to_string(),
                        },
                        ModelEvent::Usage {
                            input_tokens: 120,
                            output_tokens: 25,
                        },
                        ModelEvent::Stop(StopReason::EndTurn),
                    ]
                    .into_iter()
                    .map(Ok),
                )))
            } else {
                Ok(Box::pin(futures::stream::pending()))
            }
        }
    }

    impl ash_core::ModelClient for QueueModel {
        fn stream(&self, _request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                self.started.notify_one();
                Ok(Box::pin(futures::stream::pending()))
            } else {
                Ok(Box::pin(futures::stream::iter(
                    response("second").into_iter().map(Ok),
                )))
            }
        }
    }

    fn agent() -> Agent {
        Agent::new(ModelId::new("test-model"), Vec::new())
    }

    fn initialize(config: &AgentConfig) -> Result<Agent, AshError> {
        agent().configure(config)
    }

    fn runtime(model: Arc<dyn ash_core::ModelClient>, directory: &TempDir) -> Runtime {
        Runtime::new(model, directory.path(), initialize)
    }

    fn response(text: &str) -> Vec<ModelEvent> {
        vec![
            ModelEvent::Text(text.to_string()),
            ModelEvent::Stop(StopReason::EndTurn),
        ]
    }

    #[tokio::test]
    async fn closing_ends_all_event_streams_while_handles_remain_readable() {
        let directory = TempDir::new().unwrap();
        let runtime = runtime(Arc::new(MockModel::new([response("done")])), &directory);
        let session = runtime.start(&agent().config()).unwrap();
        let observer = session.clone();
        let first = session.events();
        let second = observer.events();
        session.submit("work").await.unwrap().wait().await.unwrap();
        session.close().await.unwrap();

        let (first, second, late) =
            tokio::time::timeout(std::time::Duration::from_secs(1), async {
                let first = first.map(Result::unwrap).collect::<Vec<_>>().await;
                let second = second.map(Result::unwrap).collect::<Vec<_>>().await;
                let late = observer.events().next().await;
                (first, second, late)
            })
            .await
            .unwrap();
        for events in [first, second] {
            assert!(matches!(events.first(), Some(SessionEvent::Started(_))));
            assert!(matches!(events.last(), Some(SessionEvent::Finished { .. })));
        }
        assert!(late.is_none());
        assert_eq!(observer.snapshot().phase, SessionPhase::Closed);
        assert_eq!(observer.snapshot().queued_turns, 0);
        let reopened = runtime.resume(session.id()).await.unwrap().unwrap();
        assert_eq!(reopened.snapshot().stats, observer.snapshot().stats);
        reopened.close().await.unwrap();
    }

    #[tokio::test]
    async fn dropping_the_last_handle_closes_the_actor_before_its_event_stream() {
        let directory = TempDir::new().unwrap();
        let session = runtime(Arc::new(PendingModel), &directory)
            .start(&agent().config())
            .unwrap();
        let snapshot = Arc::clone(&session.snapshot);
        let mut events = session.events();
        drop(session);

        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), events.next())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(snapshot.read().unwrap().phase, SessionPhase::Closed);
    }

    #[tokio::test]
    async fn a_panicked_actor_closes_events_and_rejects_accepted_turns() {
        struct PanickingModel;

        impl ash_core::ModelClient for PanickingModel {
            fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
                panic!("test model panic");
            }
        }

        let directory = TempDir::new().unwrap();
        let session = runtime(Arc::new(PanickingModel), &directory)
            .start(&agent().config())
            .unwrap();
        let events = session.events();
        let first = session.submit("first").await.unwrap();
        let second = session.submit("queued").await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            assert!(matches!(
                first.wait().await,
                Err(AshError::Session(SessionError::Closed))
            ));
            assert!(matches!(
                second.wait().await,
                Err(AshError::Session(SessionError::Closed))
            ));
            events.map(Result::unwrap).collect::<Vec<_>>().await;
        })
        .await
        .unwrap();
        assert_eq!(session.snapshot().phase, SessionPhase::Closed);
        assert_eq!(session.snapshot().queued_turns, 0);
        assert!(matches!(
            session.try_submit("later"),
            Err(AshError::Session(SessionError::Closed))
        ));
    }

    #[test]
    fn cancelling_preserves_activity_and_accepts_its_final_update() {
        let directory = TempDir::new().unwrap();
        let state = SessionActorState::new(agent(), runtime(Arc::new(PendingModel), &directory));
        let (events, _) = broadcast::channel(1);
        let turn_id = TurnId::new();
        let activity = TurnActivity {
            stats: TurnStats {
                input_tokens: 120,
                output_tokens: 25,
                ..TurnStats::default()
            },
            completed_tool_calls: 1,
        };
        state.emit(&events, SessionEvent::Started(turn_id));
        state.emit(&events, SessionEvent::Activity { turn_id, activity });
        state.mark_cancelling();
        assert_eq!(
            state.snapshot().phase,
            SessionPhase::Cancelling { turn_id, activity }
        );
        assert_eq!(state.snapshot().total_activity(), activity);

        let final_activity = TurnActivity {
            completed_tool_calls: 2,
            ..activity
        };
        state.emit(
            &events,
            SessionEvent::Activity {
                turn_id,
                activity: final_activity,
            },
        );
        assert_eq!(
            state.snapshot().phase,
            SessionPhase::Cancelling {
                turn_id,
                activity: final_activity
            }
        );
        assert_eq!(state.snapshot().stats, SessionStats::ZERO);
        state.emit(
            &events,
            SessionEvent::Discarded {
                turn_id,
                error: None,
            },
        );
        assert_eq!(state.snapshot().phase, SessionPhase::Idle);
        assert_eq!(state.snapshot().total_activity(), TurnActivity::default());
    }

    #[tokio::test]
    async fn bounds_all_accepted_turns_even_after_the_mailbox_is_drained() {
        let directory = TempDir::new().unwrap();
        let session = runtime(Arc::new(PendingModel), &directory)
            .start(&agent().config())
            .unwrap();
        let mut handles = VecDeque::new();
        for index in 0..MAX_PENDING_TURNS {
            handles.push_back(session.try_submit(format!("turn {index}")).unwrap());
            tokio::task::yield_now().await;
        }
        assert!(matches!(
            session.try_submit("overflow"),
            Err(AshError::Session(SessionError::QueueFull))
        ));
        let first = handles.pop_front().unwrap();
        first.cancellation_token().cancel();
        first.wait().await.unwrap();
        handles.push_back(session.try_submit("released slot").unwrap());
        for handle in handles {
            handle.cancellation_token().cancel();
        }
    }

    #[tokio::test]
    async fn async_submission_waits_for_capacity_without_losing_a_slot() {
        let directory = TempDir::new().unwrap();
        let session = runtime(Arc::new(PendingModel), &directory)
            .start(&agent().config())
            .unwrap();
        let mut handles = VecDeque::new();
        for _ in 0..MAX_PENDING_TURNS {
            handles.push_back(session.submit("pending").await.unwrap());
        }
        assert!(tokio::time::timeout(
            std::time::Duration::from_millis(10),
            session.submit("overflow")
        )
        .await
        .is_err());
        let first = handles.pop_front().unwrap();
        first.cancellation_token().cancel();
        first.wait().await.unwrap();
        let next = tokio::time::timeout(std::time::Duration::from_secs(1), session.submit("next"))
            .await
            .unwrap()
            .unwrap();
        handles.push_back(next);
        for handle in handles {
            handle.cancellation_token().cancel();
        }
    }

    #[tokio::test]
    async fn cancelled_manual_compaction_preserves_history_and_releases_the_actor() {
        let directory = TempDir::new().unwrap();
        let runtime = runtime(Arc::new(PendingModel), &directory);
        let mut state = SessionActorState::new(agent(), runtime);
        state.conversation.push(
            Arc::new(Turn {
                id: TurnId::new(),
                input: Input::user("history"),
                steps: Vec::new(),
                result: TurnResult::Stopped(StopReason::EndTurn),
                stats: Default::default(),
            }),
            None,
        );
        let session = Session::spawn(state);
        let cancellation = CancellationToken::new();
        let running = session.clone();
        let token = cancellation.clone();
        let task = tokio::spawn(async move { running.compact_with_cancellation(token).await });
        tokio::task::yield_now().await;
        assert_eq!(session.snapshot().phase, SessionPhase::Compacting);
        cancellation.cancel();
        assert!(matches!(
            tokio::time::timeout(std::time::Duration::from_secs(1), task)
                .await
                .unwrap()
                .unwrap(),
            Err(AshError::Cancelled)
        ));
        let conversation = session.conversation().await.unwrap();
        assert_eq!(conversation.turns().len(), 1);
        assert!(conversation.summary().is_none());
        assert_eq!(session.snapshot().phase, SessionPhase::Idle);
    }

    #[tokio::test]
    async fn manual_compaction_usage_is_counted_and_restored_even_when_summary_is_rejected() {
        fn used(text: String, input_tokens: u64, output_tokens: u64) -> Vec<ModelEvent> {
            vec![
                ModelEvent::Text(text),
                ModelEvent::Usage {
                    input_tokens,
                    output_tokens,
                },
                ModelEvent::Stop(StopReason::EndTurn),
            ]
        }

        let directory = TempDir::new().unwrap();
        let runtime = runtime(
            Arc::new(MockModel::new([
                used("history ".repeat(500), 10, 1),
                used("short summary".into(), 40, 5),
                used("ok".into(), 20, 2),
                used("too long ".repeat(800), 60, 7),
            ])),
            &directory,
        );
        let session = runtime.start(&agent().config()).unwrap();
        let id = session.id();
        session.submit("first").await.unwrap().wait().await.unwrap();
        assert!(session.compact().await.unwrap());
        assert_eq!(session.snapshot().stats.usage.input_tokens, 50);
        assert_eq!(session.snapshot().stats.usage.output_tokens, 6);
        assert_eq!(session.snapshot().stats.turns, 1);

        session
            .submit("second")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert!(!session.compact().await.unwrap());
        let expected = session.snapshot().stats;
        assert_eq!(expected.usage.input_tokens, 130);
        assert_eq!(expected.usage.output_tokens, 15);
        assert_eq!(expected.turns, 2);
        assert_eq!(session.conversation().await.unwrap().turns().len(), 1);

        session.close().await.unwrap();
        let resumed = runtime.resume(id).await.unwrap().unwrap();
        assert_eq!(resumed.snapshot().stats, expected);
        assert_eq!(resumed.conversation().await.unwrap().turns().len(), 1);
    }

    #[tokio::test]
    async fn dropping_manual_compaction_cancels_the_model_wait() {
        let directory = TempDir::new().unwrap();
        let runtime = runtime(Arc::new(PendingModel), &directory);
        let mut state = SessionActorState::new(agent(), runtime);
        state.conversation.push(
            Arc::new(Turn {
                id: TurnId::new(),
                input: Input::user("history"),
                steps: Vec::new(),
                result: TurnResult::Stopped(StopReason::EndTurn),
                stats: Default::default(),
            }),
            None,
        );
        let session = Session::spawn(state);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), session.compact())
                .await
                .is_err()
        );
        let conversation =
            tokio::time::timeout(std::time::Duration::from_secs(1), session.conversation())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(conversation.turns().len(), 1);
        assert!(conversation.summary().is_none());
    }

    #[tokio::test]
    async fn undo_forks_the_prefix_without_changing_the_original() {
        let directory = TempDir::new().unwrap();
        let runtime = runtime(
            Arc::new(MockModel::new([response("one"), response("two")])),
            &directory,
        );
        let session = runtime.start(&agent().config()).unwrap();
        session.submit("first").await.unwrap().wait().await.unwrap();
        session
            .submit("second")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();

        let fork = session.undo().await.unwrap().unwrap();

        assert_eq!(fork.input, Input::user("second"));
        assert_eq!(fork.session.conversation().await.unwrap().turns().len(), 1);
        assert_eq!(session.conversation().await.unwrap().turns().len(), 2);
        let data = tokio::fs::read_to_string(
            directory
                .path()
                .join(format!("{}.jsonl", fork.session.id())),
        )
        .await
        .unwrap();
        let records = data
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(records.len(), 4);
        assert_eq!(records[1]["type"], "turn_start");
        assert_eq!(records[2]["type"], "turn_step");
        assert_eq!(records[3]["summary"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn fork_before_the_first_turn_stays_in_memory() {
        let directory = TempDir::new().unwrap();
        let runtime = runtime(Arc::new(MockModel::new([response("one")])), &directory);
        let session = runtime.start(&agent().config()).unwrap();
        let turn = session.submit("first").await.unwrap().wait().await.unwrap();

        let fork = session.fork_at(turn.id).await.unwrap().unwrap();

        assert_eq!(fork.input, Input::user("first"));
        assert!(fork
            .session
            .conversation()
            .await
            .unwrap()
            .turns()
            .is_empty());
        assert!(!tokio::fs::try_exists(
            directory
                .path()
                .join(format!("{}.jsonl", fork.session.id()))
        )
        .await
        .unwrap());
    }

    #[tokio::test]
    async fn fork_preserves_a_checkpoint_before_the_selected_loaded_turn() {
        let directory = TempDir::new().unwrap();
        let runtime = runtime(Arc::new(MockModel::new([])), &directory);
        let mut state = SessionActorState::new(agent(), runtime);
        state.conversation.compact("older turns".to_string());
        let selected = Arc::new(Turn {
            id: TurnId::new(),
            input: Input::user("selected"),
            steps: Vec::new(),
            result: TurnResult::Stopped(StopReason::EndTurn),
            stats: TurnStats::default(),
        });
        state.conversation.push(Arc::clone(&selected), None);

        let (fork, input) = state.fork_at(selected.id).await.unwrap().unwrap();
        let fork_id = fork.identity.id();

        assert_eq!(input, selected.input);
        assert_eq!(fork.conversation.summary(), Some("older turns"));
        assert!(fork.conversation.turns().is_empty());
        drop(fork);

        let stored = state.store.load(fork_id).await.unwrap().unwrap();
        assert_eq!(stored.conversation.summary(), Some("older turns"));
        assert!(stored.conversation.turns().is_empty());
    }

    #[tokio::test]
    async fn child_sessions_reject_fork_and_undo_even_when_empty() {
        let directory = TempDir::new().unwrap();
        let runtime = runtime(Arc::new(MockModel::new([])), &directory);
        let child = runtime
            .start_child(&agent().config(), SessionIdentity::root(SessionId::new()))
            .unwrap();

        assert!(matches!(
            child.undo().await,
            Err(AshError::Session(SessionError::ChildSession))
        ));
        assert!(matches!(
            child.fork_at(TurnId::new()).await,
            Err(AshError::Session(SessionError::ChildSession))
        ));
    }

    #[tokio::test]
    async fn cancellation_without_tools_or_a_successor_discards_the_turn() {
        let directory = TempDir::new().unwrap();
        let runtime = runtime(Arc::new(PendingModel), &directory);
        let session = runtime.start(&agent().config()).unwrap();
        let mut handle = session.submit("cancel me").await.unwrap();
        handle.wait_started().await.unwrap();
        let running = session.snapshot();
        assert_eq!(running.identity, session.identity());
        assert!(
            matches!(running.phase, SessionPhase::Running { turn_id, .. } if turn_id == handle.id())
        );
        assert!(matches!(
            session.close().await,
            Err(AshError::Session(SessionError::Busy))
        ));
        assert!(matches!(
            session.snapshot().phase,
            SessionPhase::Running { .. }
        ));
        session.cancel().await.unwrap();

        assert!(matches!(handle.wait().await, Err(AshError::Cancelled)));
        assert!(session.conversation().await.unwrap().turns().is_empty());
        let idle = session.snapshot();
        assert_eq!(idle.phase, SessionPhase::Idle);
        assert_eq!(idle.stats, SessionStats::ZERO);
        assert!(idle.context.is_some());
        assert!(matches!(running.phase, SessionPhase::Running { .. }));
        session.close().await.unwrap();
        assert_eq!(session.snapshot().phase, SessionPhase::Closed);
        assert_eq!(session.snapshot().context, idle.context);
        assert!(
            !tokio::fs::try_exists(directory.path().join(format!("{}.jsonl", session.id())))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn cancellation_is_committed_when_a_successor_is_queued() {
        let directory = TempDir::new().unwrap();
        let model = Arc::new(QueueModel {
            calls: AtomicUsize::new(0),
            started: tokio::sync::Notify::new(),
        });
        let runtime = runtime(model.clone(), &directory);
        let session = runtime.start(&agent().config()).unwrap();
        let first = session.submit("first").await.unwrap();
        model.started.notified().await;
        let second = session.submit("second").await.unwrap();
        assert!(session.conversation().await.unwrap().turns().is_empty());
        assert_eq!(session.snapshot().queued_turns, 1);
        assert!(
            matches!(session.snapshot().phase, SessionPhase::Running { turn_id, .. } if turn_id == first.id())
        );
        assert!(matches!(
            session.undo().await,
            Err(AshError::Session(SessionError::Busy))
        ));
        assert!(matches!(
            session.fork_at(first.id()).await,
            Err(AshError::Session(SessionError::Busy))
        ));
        assert!(matches!(
            session.compact().await,
            Err(AshError::Session(SessionError::Busy))
        ));

        first.cancellation_token().cancel();
        let first = first.wait().await.unwrap();
        second.wait().await.unwrap();

        assert_eq!(first.result, TurnResult::Cancelled);
        let conversation = session.conversation().await.unwrap();
        assert_eq!(conversation.turns().len(), 2);
        assert_eq!(conversation.turns()[0].result, TurnResult::Cancelled);
        assert_eq!(session.snapshot().queued_turns, 0);
        assert_eq!(session.snapshot().phase, SessionPhase::Idle);
    }

    #[tokio::test]
    async fn step_is_persisted_and_published_before_the_turn_finishes() {
        let directory = TempDir::new().unwrap();
        let model = Arc::new(StepThenPendingModel {
            calls: AtomicUsize::new(0),
        });
        let tool = define_tool("test", "test", |_, (): ()| async { Ok("done") }).unwrap();
        let runtime = runtime(model, &directory);
        let base = Agent::new(ModelId::new("test-model"), vec![tool]);
        let config = base.config();
        let runtime = runtime.with_initializer(move |config, _| base.clone().configure(config));
        let session = runtime.start(&config).unwrap();
        let mut events = session.events();
        let handle = session.submit("run").await.unwrap();

        let committed = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            let mut tool_finished = false;
            loop {
                match events.next().await {
                    Some(Ok(SessionEvent::ToolFinished { .. })) => tool_finished = true,
                    Some(Ok(event @ SessionEvent::StepCommitted { .. })) => {
                        assert!(tool_finished);
                        break event;
                    }
                    Some(Ok(_)) | Some(Err(_)) => {}
                    None => panic!("session event stream closed"),
                }
            }
        })
        .await
        .unwrap();
        assert!(matches!(
            committed,
            SessionEvent::StepCommitted { index: 0, .. }
        ));
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while !matches!(events.next().await, Some(Ok(SessionEvent::Activity { activity, .. })) if activity.completed_tool_calls == 1) {}
        }).await.unwrap();
        let running = session.snapshot();
        assert_eq!(running.stats, SessionStats::ZERO);
        assert_eq!(running.total_activity().stats.input_tokens, 120);
        assert_eq!(running.total_activity().stats.output_tokens, 25);
        assert_eq!(running.total_activity().completed_tool_calls, 1);
        assert!(running.context.is_some());

        let path = directory.path().join(format!("{}.jsonl", session.id()));
        let records = tokio::fs::read_to_string(&path).await.unwrap();
        let types = records
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["type"].clone())
            .collect::<Vec<_>>();
        assert_eq!(types, ["init", "turn_start", "turn_step"]);

        handle.cancellation_token().cancel();
        let turn = handle.wait().await.unwrap();
        assert_eq!(turn.result, TurnResult::Cancelled);
        let settled = session.snapshot();
        assert_eq!(settled.phase, SessionPhase::Idle);
        assert_eq!(settled.last_turn, Some(turn.id));
        assert_eq!(settled.total_activity().stats.input_tokens, 120);
        assert_eq!(settled.total_activity().stats.output_tokens, 25);
        assert_eq!(settled.total_activity().completed_tool_calls, 1);
        assert!(settled.context.is_some());
        assert_eq!(running.stats, SessionStats::ZERO);
        let records = tokio::fs::read_to_string(path).await.unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(records.lines().last().unwrap()).unwrap()
                ["type"],
            "turn_end"
        );
    }
}
