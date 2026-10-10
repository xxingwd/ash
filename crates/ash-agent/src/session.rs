use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, RwLock, Weak},
};

use ash_core::{
    AcceptedInput, AcceptedMessage, AshError, CancellationToken, ContextUsage, Conversation, Input,
    MessageId, SessionError, SessionEvent, SessionHistory, SessionId, SessionIdentity,
    SessionInput, SessionPhase, SessionSnapshot, SessionStats, Step, SubmissionId, ToolOutput,
    Turn, TurnActivity, TurnId, TurnResult, TurnStats,
};
use tokio::sync::{broadcast, mpsc, oneshot, Notify};
use tokio_stream::wrappers::BroadcastStream;

use crate::{
    engine::{compact, run_turn, EngineOutcome, StepCommitter, TurnChannels},
    jsonl::{OpenedSession, SessionWriter, TurnStart},
    Agent, AgentConfig, Runtime,
};

const EMPTY_INPUT_ERROR: &str = "session input cannot be empty";
type TurnReply = oneshot::Sender<Result<Arc<Turn>, AshError>>;

#[derive(Clone)]
pub struct Session {
    snapshot: Arc<RwLock<Arc<SessionSnapshot>>>,
    identity: SessionIdentity,
    commands: mpsc::UnboundedSender<Command>,
    // Keep subscription access without keeping the actor's producer alive.
    events: Arc<broadcast::Receiver<SessionEvent>>,
    changes: Arc<Notify>,
}

#[derive(Clone)]
pub(crate) struct WeakSession {
    snapshot: Weak<RwLock<Arc<SessionSnapshot>>>,
    identity: SessionIdentity,
    commands: mpsc::WeakUnboundedSender<Command>,
    events: Weak<broadcast::Receiver<SessionEvent>>,
    changes: Weak<Notify>,
}

impl WeakSession {
    pub(crate) fn upgrade(&self) -> Option<Session> {
        Some(Session {
            snapshot: self.snapshot.upgrade()?,
            identity: self.identity,
            commands: self.commands.upgrade()?,
            events: self.events.upgrade()?,
            changes: self.changes.upgrade()?,
        })
    }
}

pub struct Submission {
    id: MessageId,
    cancellation: CancellationToken,
    completion: oneshot::Receiver<Result<Arc<Turn>, AshError>>,
}

/// History and a subscription captured at the same actor command boundary.
pub struct SessionObservation {
    pub history: SessionHistory,
    pub events: BroadcastStream<SessionEvent>,
}

pub struct ForkedSession {
    pub session: Session,
    pub input: Input,
}

/// An immutable history split captured at an idle actor boundary.
struct ForkPlan {
    config: AgentConfig,
    runtime: Runtime,
    conversation: Conversation,
    input: Input,
}

impl ForkPlan {
    async fn prepare(
        self,
        identity: SessionIdentity,
    ) -> Result<(SessionActorState, Input), AshError> {
        let agent = self
            .runtime
            .initialize_async(&self.config, identity)
            .await?;
        let mut state = SessionActorState::with_identity(agent, self.runtime, identity);
        if self.conversation.summary().is_some() || !self.conversation.turns().is_empty() {
            let title_input = self
                .conversation
                .turns()
                .first()
                .map_or_else(|| self.input.clone(), |turn| turn.input.input());
            state.update_snapshot(|snapshot| {
                snapshot.title = Some(crate::jsonl::input_title(&title_input))
            });
            if let Err(error) = state.writer().seed(&self.conversation, &title_input).await {
                if let Some(writer) = state.writer.take() {
                    if let Err(cleanup) = writer.discard().await {
                        return Err(AshError::Config(format!(
                            "{error}; failed to remove incomplete fork: {cleanup}"
                        )));
                    }
                }
                return Err(error);
            }
        }
        state.conversation = self.conversation;
        Ok((state, self.input))
    }

    async fn start(self) -> Result<ForkedSession, AshError> {
        let identity = SessionIdentity::root(SessionId::new());
        let runtime = self.runtime.clone();
        let (state, input) = self.prepare(identity).await?;
        let seeded = state.writer.is_some();
        match Session::start(state).await {
            Ok(session) => Ok(ForkedSession { session, input }),
            Err(error) => {
                if seeded {
                    if let Err(cleanup) = runtime.session_store().discard_fork(identity.id()).await
                    {
                        return Err(AshError::Config(format!(
                            "{error}; failed to remove incomplete fork: {cleanup}"
                        )));
                    }
                }
                Err(error)
            }
        }
    }
}

enum Shutdown {
    Failed,
    Closing(oneshot::Sender<Result<(), AshError>>),
}

struct QueuedMessage {
    accepted: AcceptedMessage,
    legacy_turn: Option<TurnId>,
    order: usize,
    cancellation: CancellationToken,
    completion: Option<TurnReply>,
}

enum Command {
    CloseIdle(oneshot::Sender<Result<(), AshError>>),
    Close(oneshot::Sender<Result<(), AshError>>),
    Cancel(oneshot::Sender<Result<(), AshError>>),
    Configuration(oneshot::Sender<Result<AgentConfig, AshError>>),
    SetModel {
        model: ash_core::ModelId,
        context_window: usize,
        reply: oneshot::Sender<Result<(), AshError>>,
    },
    Submit {
        turn: QueuedMessage,
        reply: oneshot::Sender<Result<MessageId, AshError>>,
    },
    Drain {
        targets: Vec<SessionId>,
        reply: oneshot::Sender<Result<ToolOutput, AshError>>,
    },
    Observe(oneshot::Sender<Result<SessionObservation, AshError>>),
    History(oneshot::Sender<Result<SessionHistory, AshError>>),
    Undo(oneshot::Sender<Result<Option<ForkPlan>, AshError>>),
    Fork {
        turn_id: TurnId,
        reply: oneshot::Sender<Result<Option<ForkPlan>, AshError>>,
    },
    Compact {
        cancellation: CancellationToken,
        reply: oneshot::Sender<Result<bool, AshError>>,
    },
}

impl Session {
    pub(crate) fn downgrade(&self) -> WeakSession {
        WeakSession {
            snapshot: Arc::downgrade(&self.snapshot),
            identity: self.identity,
            commands: self.commands.downgrade(),
            events: Arc::downgrade(&self.events),
            changes: Arc::downgrade(&self.changes),
        }
    }
    pub(crate) async fn start(state: SessionActorState) -> Result<Self, AshError> {
        let (ready, result) = oneshot::channel();
        let session = Self::spawn_actor(state, Some(ready));
        result.await.map_err(|_| closed())??;
        Ok(session)
    }

    pub(crate) fn spawn(state: SessionActorState) -> Self {
        Self::spawn_actor(state, None)
    }

    fn spawn_actor(
        mut state: SessionActorState,
        ready: Option<oneshot::Sender<Result<(), AshError>>>,
    ) -> Self {
        let identity = state.identity;
        state.settle();
        let snapshot = Arc::clone(&state.snapshot);
        let actor_snapshot = Arc::clone(&snapshot);
        let (commands, command_rx) = mpsc::unbounded_channel();
        let (actor_events, events) = broadcast::channel(256);
        state.events = Some(actor_events.clone());
        let changes = Arc::clone(&state.changes);
        let actor_changes = Arc::clone(&changes);
        let runtime = state.runtime.clone();
        let session = Self {
            snapshot,
            identity,
            commands,
            events: Arc::new(events),
            changes,
        };
        runtime.register(&session);
        tokio::spawn(async move {
            let reply = match futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(
                run_session(state, command_rx, &actor_events, ready),
            ))
            .await
            {
                Ok(reply) => reply,
                Err(panic) => {
                    tracing::error!(session_id = %identity.id(), message = %panic_payload(panic.as_ref()), "session actor panicked");
                    None
                }
            };
            {
                let mut snapshot = actor_snapshot
                    .write()
                    .unwrap_or_else(|error| error.into_inner());
                let snapshot = Arc::make_mut(&mut snapshot);
                snapshot.phase = SessionPhase::Closed;
                snapshot.current_input = None;
            }
            actor_changes.notify_waiters();
            if let Some(reply) = reply {
                let _ = reply.send(Ok(()));
            }
        });
        session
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
    pub async fn cancel_current(&self) -> Result<(), AshError> {
        self.ask(Command::Cancel).await
    }

    /// Stop scheduling, settle the current turn, and retain queued inputs on disk.
    pub async fn close(&self) -> Result<(), AshError> {
        self.ask(Command::Close).await
    }

    /// Close atomically at an idle boundary with no queued inputs.
    pub async fn close_idle(&self) -> Result<(), AshError> {
        self.ask(Command::CloseIdle).await
    }

    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.commands.is_closed()
    }

    pub async fn submit(&self, input: impl Into<SessionInput>) -> Result<Submission, AshError> {
        let input = input.into();
        if input.is_empty() {
            return Err(AshError::Config(EMPTY_INPUT_ERROR.into()));
        }
        let id = MessageId::new();
        let cancellation = CancellationToken::new();
        let (completion_tx, completion) = oneshot::channel();
        self.ask(|reply| Command::Submit {
            turn: QueuedMessage {
                accepted: AcceptedMessage {
                    id,
                    message: input,
                    submission_id: None,
                },
                legacy_turn: None,
                order: 0,
                cancellation: cancellation.clone(),
                completion: Some(completion_tx),
            },
            reply,
        })
        .await?;
        Ok(Submission {
            id,
            cancellation,
            completion,
        })
    }

    /// Durable idempotent acceptance. Retries return the same message identity.
    pub async fn submit_once(
        &self,
        key: SubmissionId,
        input: impl Into<SessionInput>,
    ) -> Result<MessageId, AshError> {
        let message = input.into();
        if key.0.trim().is_empty() || message.is_empty() {
            return Err(AshError::Config(
                "submission id and message must be nonempty".into(),
            ));
        }
        self.ask(|reply| Command::Submit {
            turn: QueuedMessage {
                accepted: AcceptedMessage {
                    id: MessageId::new(),
                    message,
                    submission_id: Some(key),
                },
                legacy_turn: None,
                order: 0,
                cancellation: CancellationToken::new(),
                completion: None,
            },
            reply,
        })
        .await
    }

    /// Reserve matching pending messages for the running tool batch. Commit confirms consumption.
    pub async fn take_messages(&self, targets: Vec<SessionId>) -> Result<ToolOutput, AshError> {
        self.ask(|reply| Command::Drain { targets, reply }).await
    }

    pub async fn observe(&self) -> Result<SessionObservation, AshError> {
        self.ask(Command::Observe).await
    }

    /// Business wake-up only. Display clients use `events()` and `snapshot()`.
    #[must_use]
    pub fn changes(&self) -> Arc<Notify> {
        Arc::clone(&self.changes)
    }

    /// Observe pending input without consuming it. The active turn owns execution.
    pub async fn wait_for_input(&self) -> Result<(), AshError> {
        loop {
            let changed = self.changes.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let snapshot = self.snapshot();
            if self.is_closed()
                || matches!(snapshot.phase, SessionPhase::Closing | SessionPhase::Closed)
            {
                return Err(closed());
            }
            if snapshot.queued_turns > 0 {
                return Ok(());
            }
            changed.await;
        }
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

    /// Read committed history and execution state at the same actor boundary.
    pub async fn history(&self) -> Result<SessionHistory, AshError> {
        self.ask(Command::History).await
    }

    pub async fn undo(&self) -> Result<Option<ForkedSession>, AshError> {
        self.start_fork(self.ask(Command::Undo).await?).await
    }

    pub async fn fork_at(&self, turn_id: TurnId) -> Result<Option<ForkedSession>, AshError> {
        self.start_fork(self.ask(|reply| Command::Fork { turn_id, reply }).await?)
            .await
    }

    async fn start_fork(&self, plan: Option<ForkPlan>) -> Result<Option<ForkedSession>, AshError> {
        match plan {
            Some(plan) => plan.start().await.map(Some),
            None => Ok(None),
        }
    }

    pub async fn compact(&self, cancellation: CancellationToken) -> Result<bool, AshError> {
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
        self.commands.send(command(reply)).map_err(|_| closed())?;
        result.await.map_err(|_| closed())?
    }
}

impl Submission {
    #[must_use]
    pub const fn id(&self) -> MessageId {
        self.id
    }

    pub fn cancel(&self) {
        self.cancellation.cancel();
    }

    /// Await the durable turn; execution failures are recorded in `TurnResult`.
    pub async fn wait(self) -> Result<Arc<Turn>, AshError> {
        self.completion.await.map_err(|_| closed())?
    }
}

async fn run_session(
    mut state: SessionActorState,
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: &broadcast::Sender<SessionEvent>,
    ready: Option<oneshot::Sender<Result<(), AshError>>>,
) -> Option<oneshot::Sender<Result<(), AshError>>> {
    if let Err(error) = state.runtime.activate(state.identity).await {
        tracing::error!(%error, "session initialization failed");
        drop(state);
        if let Some(ready) = ready {
            let _ = ready.send(Err(error));
        }
        return None;
    }
    if let Some(ready) = ready {
        let _ = ready.send(Ok(()));
    }
    let mut queue = std::mem::take(&mut state.restored_queue);
    loop {
        for _ in 0..64 {
            if state.shutdown.is_some() {
                break;
            }
            let Ok(command) = commands.try_recv() else {
                break;
            };
            dispatch_idle(command, &mut state, &mut queue, &mut commands).await;
        }
        match state.shutdown.take() {
            Some(Shutdown::Closing(reply)) => {
                state.update_snapshot(|snapshot| snapshot.phase = SessionPhase::Closing);
                drop(state);
                return Some(reply);
            }
            Some(Shutdown::Failed) => break,
            None => {}
        }
        if let Some(turn) = queue.pop_front() {
            run_queued_turn(&mut state, turn, &mut queue, &mut commands, events).await;
            continue;
        }
        let Some(command) = commands.recv().await else {
            break;
        };
        dispatch_idle(command, &mut state, &mut queue, &mut commands).await;
    }
    None
}

async fn run_queued_turn(
    state: &mut SessionActorState,
    queued: QueuedMessage,
    queue: &mut VecDeque<QueuedMessage>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    events: &broadcast::Sender<SessionEvent>,
) {
    let QueuedMessage {
        accepted,
        cancellation,
        completion,
        legacy_turn,
        order: _,
    } = queued;
    let id = legacy_turn.unwrap_or_default();
    let input = accepted.message.clone();
    state.update_snapshot(|snapshot| {
        snapshot.queued_turns = queue.len();
        snapshot.current_input = Some(Arc::new(AcceptedInput {
            id,
            input: input.clone(),
        }));
        snapshot.phase = SessionPhase::Running {
            turn_id: id,
            activity: TurnActivity::default(),
        };
    });
    let started = if legacy_turn.is_some() {
        state
            .writer()
            .start(TurnStart {
                id,
                input: input.clone(),
            })
            .await
    } else {
        state.writer().start_message(id, &accepted).await
    };
    if let Err(error) = started {
        state.fail();
        state.update_snapshot(|snapshot| snapshot.queued_turns += 1);
        if let Some(completion) = completion {
            let _ = completion.send(Err(error));
        }
        return;
    }
    state.emit(
        events,
        SessionEvent::Started {
            turn_id: id,
            input: Arc::new(accepted.message),
        },
    );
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
    let mut commands_open = true;
    let mut live_open = true;
    let mut commits_open = true;
    let outcome = loop {
        tokio::select! {
            biased;
            outcome = &mut execution => break outcome,
            () = cancellation.cancelled(), if matches!(state.snapshot().phase, SessionPhase::Running { .. }) => {
                state.mark_cancelling();
            }
            commit = commits.recv(), if commits_open && commit_error.is_none() => {
                let Some(commit) = commit else {
                    commits_open = false;
                    continue;
                };
                while let Ok(event) = live_rx.try_recv() {
                    state.emit(events, event);
                }
                match state
                    .commit_step(Arc::clone(&commit.step))
                    .await
                {
                    Ok(()) => {
                        state.rollback_messages(queue);
                        state.emit(
                            events,
                            SessionEvent::StepCommitted {
                                turn_id: id,
                                index: committed_steps,
                                step: commit.step,
                            },
                        );
                        committed_steps += 1;
                        let _ = commit.reply.send(Ok(()));
                    }
                    Err(error) => {
                        state.fail();
                        commit_error = Some(error.to_string());
                        cancellation.cancel();
                        let _ = commit.reply.send(Err(error));
                    }
                }
            }
            event = live_rx.recv(), if live_open => {
                if let Some(event) = event {
                    state.emit(events, event);
                } else {
                    live_open = false;
                }
            }
            command = commands.recv(), if commands_open && state.shutdown.is_none() => {
                let Some(command) = command else {
                    commands_open = false;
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
    for _ in 0..64 {
        if state.shutdown.is_some() {
            break;
        }
        let Ok(command) = commands.try_recv() else {
            break;
        };
        dispatch(command, state, queue, Some(&cancellation)).await;
    }

    state.rollback_messages(queue);
    let result = if let Some(error) = commit_error {
        state.fail();
        state.emit(
            events,
            SessionEvent::Discarded {
                turn_id: id,
                error: Some(error.clone()),
            },
        );
        Err(outcome.error.unwrap_or_else(|| AshError::Config(error)))
    } else {
        commit_outcome(state, outcome, events).await
    };
    if let Some(completion) = completion {
        let _ = completion.send(result);
    }
}

async fn commit_outcome(
    state: &mut SessionActorState,
    outcome: EngineOutcome,
    events: &broadcast::Sender<SessionEvent>,
) -> Result<Arc<Turn>, AshError> {
    let turn = Arc::clone(&outcome.turn);
    let summary = outcome.summary;
    if let Err(error) = state.commit_turn(Arc::clone(&turn), summary.clone()).await {
        state.fail();
        state.emit(
            events,
            SessionEvent::Discarded {
                turn_id: turn.id,
                error: Some(error.to_string()),
            },
        );
        return Err(error);
    }
    state
        .runtime
        .completed(state.identity, Arc::clone(&turn))
        .await;
    state.emit(
        events,
        SessionEvent::Finished {
            turn: Arc::clone(&turn),
            summary,
        },
    );
    Ok(turn)
}

async fn dispatch_idle(
    command: Command,
    state: &mut SessionActorState,
    queue: &mut VecDeque<QueuedMessage>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
) {
    let Command::Compact {
        cancellation,
        reply,
    } = command
    else {
        dispatch(command, state, queue, None).await;
        return;
    };
    if !queue.is_empty() {
        reject_busy(reply);
        return;
    }
    state.update_snapshot(|snapshot| snapshot.phase = SessionPhase::Compacting);
    let model = state.runtime.model_handle();
    let agent = state.agent.clone();
    let conversation = state.conversation.clone();
    let operation = compact(
        model.as_ref(),
        &agent,
        &conversation,
        state.identity.root_id(),
        &cancellation,
    );
    tokio::pin!(operation);
    let outcome = loop {
        tokio::select! {
            biased;
            outcome = &mut operation => break outcome,
            command = commands.recv(), if state.shutdown.is_none() => {
                match command {
                    Some(command) => dispatch(command, state, queue, Some(&cancellation)).await,
                    None => { cancellation.cancel(); break operation.await; }
                }
            }
        }
    };
    let result = state.finish_compaction(outcome).await;
    state.settle();
    if state.writer.as_ref().is_some_and(SessionWriter::is_failed) {
        state.fail();
    }
    let _ = reply.send(result);
}

async fn dispatch(
    command: Command,
    state: &mut SessionActorState,
    queue: &mut VecDeque<QueuedMessage>,
    cancellation: Option<&CancellationToken>,
) {
    dispatch_command(command, state, queue, cancellation).await;
    if state.writer.as_ref().is_some_and(SessionWriter::is_failed) {
        state.fail();
        if let Some(cancellation) = cancellation {
            cancellation.cancel();
        }
    }
}

async fn dispatch_command(
    command: Command,
    state: &mut SessionActorState,
    queue: &mut VecDeque<QueuedMessage>,
    cancellation: Option<&CancellationToken>,
) {
    let busy = cancellation.is_some();
    match command {
        Command::CloseIdle(reply) if busy || !queue.is_empty() => reject_busy(reply),
        Command::Close(reply) | Command::CloseIdle(reply) => {
            if state.shutdown.is_some() {
                let _ = reply.send(Err(SessionError::Closed.into()));
            } else {
                state.shutdown = Some(Shutdown::Closing(reply));
                if let Some(cancellation) = cancellation {
                    cancellation.cancel();
                    state.mark_cancelling();
                }
            }
        }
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
        Command::Undo(reply) | Command::Fork { reply, .. } if busy || !queue.is_empty() => {
            reject_busy(reply)
        }
        Command::Submit { turn, reply } => {
            accept_input(state, queue, cancellation, turn, reply).await;
        }
        Command::Drain { targets, reply } => {
            let result = if !busy || cancellation.is_some_and(CancellationToken::is_cancelled) {
                Err(SessionError::Busy.into())
            } else {
                let receipt = MessageId::new();
                let (taken, remaining): (VecDeque<_>, VecDeque<_>) =
                    queue.drain(..).partition(|entry| {
                        entry
                            .accepted
                            .message
                            .sender_id()
                            .is_some_and(|id| targets.contains(&id))
                    });
                *queue = remaining;
                let output = ToolOutput {
                    messages: taken
                        .iter()
                        .map(|entry| entry.accepted.message.clone())
                        .collect(),
                    inbox_receipt: Some(receipt),
                    ..Default::default()
                };
                state
                    .pending_messages
                    .insert(receipt, taken.into_iter().collect());
                state.update_snapshot(|snapshot| snapshot.queued_turns = queue.len());
                Ok(output)
            };
            let _ = reply.send(result);
        }
        Command::Observe(reply) => {
            let result = state
                .events
                .as_ref()
                .map(|events| SessionObservation {
                    events: BroadcastStream::new(events.subscribe()),
                    history: SessionHistory {
                        conversation: state.conversation.clone(),
                        snapshot: state.snapshot(),
                        active: state.snapshot().current_input.clone().map(|input| {
                            ash_core::ActiveTurn {
                                input,
                                steps: state.active_steps.clone(),
                            }
                        }),
                    },
                })
                .ok_or_else(closed);
            let _ = reply.send(result);
        }
        Command::History(reply) => {
            let _ =
                reply.send(Ok(SessionHistory {
                    conversation: state.conversation.clone(),
                    snapshot: state.snapshot(),
                    active: state.snapshot().current_input.clone().map(|input| {
                        ash_core::ActiveTurn {
                            input,
                            steps: state.active_steps.clone(),
                        }
                    }),
                }));
        }
        Command::Undo(reply) => {
            let _ = reply.send(state.undo());
        }
        Command::Fork { turn_id, reply } => {
            let _ = reply.send(state.fork_at(turn_id));
        }
        Command::Compact { reply, .. } => reject_busy(reply),
    }
}

async fn accept_input(
    state: &mut SessionActorState,
    queue: &mut VecDeque<QueuedMessage>,
    cancellation: Option<&CancellationToken>,
    mut turn: QueuedMessage,
    reply: oneshot::Sender<Result<MessageId, AshError>>,
) {
    if let Some(key) = &turn.accepted.submission_id {
        if let Some(previous) = state.submissions.get(key) {
            let result = if previous.message == turn.accepted.message {
                Ok(previous.id)
            } else {
                Err(SessionError::SubmissionConflict.into())
            };
            let _ = reply.send(result);
            return;
        }
    }
    match state.writer().accept_message(turn.accepted.clone()).await {
        Ok(()) => {
            let title = state.snapshot().title.clone().or_else(|| {
                Some(crate::jsonl::input_title(&Input::user(
                    turn.accepted.message.text(),
                )))
            });
            let id = turn.accepted.id;
            if let Some(key) = &turn.accepted.submission_id {
                state.submissions.insert(key.clone(), turn.accepted.clone());
            }
            turn.order = state.next_message_order;
            state.next_message_order += 1;
            queue.push_back(turn);
            state.update_snapshot(|snapshot| {
                snapshot.title = title;
                snapshot.queued_turns = queue.len();
            });
            let _ = reply.send(Ok(id));
        }
        Err(error) => {
            state.fail();
            if let Some(cancellation) = cancellation {
                cancellation.cancel();
            }
            let _ = reply.send(Err(error));
        }
    }
}

fn reject_busy<T>(reply: oneshot::Sender<Result<T, AshError>>) {
    let _ = reply.send(Err(SessionError::Busy.into()));
}

fn publish(events: &broadcast::Sender<SessionEvent>, event: SessionEvent) {
    match &event {
        SessionEvent::Started { turn_id, .. } => tracing::info!(%turn_id, "turn started"),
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
        TurnResult::Interrupted => "interrupted",
        TurnResult::Truncated => "truncated",
        TurnResult::Failed(_) => "failed",
        TurnResult::Yielded => "yielded",
    }
}

pub(crate) struct SessionActorState {
    snapshot: Arc<RwLock<Arc<SessionSnapshot>>>,
    identity: SessionIdentity,
    agent: Agent,
    runtime: Runtime,
    conversation: Conversation,
    active_steps: Vec<Arc<Step>>,
    writer: Option<SessionWriter>,
    restored_queue: VecDeque<QueuedMessage>,
    pending_messages: HashMap<MessageId, Vec<QueuedMessage>>,
    submissions: HashMap<SubmissionId, AcceptedMessage>,
    next_message_order: usize,
    events: Option<broadcast::Sender<SessionEvent>>,
    changes: Arc<Notify>,
    shutdown: Option<Shutdown>,
}

impl SessionActorState {
    fn fail(&mut self) {
        if let Some(Shutdown::Closing(reply)) = self.shutdown.take() {
            let _ = reply.send(Err(closed()));
        }
        self.shutdown = Some(Shutdown::Failed);
    }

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
        let snapshot = Arc::make_mut(&mut snapshot);
        update(snapshot);
        self.changes.notify_waiters();
    }

    fn settle(&mut self) {
        self.active_steps.clear();
        let stats = self.conversation.stats();
        let last_turn = self.conversation.turns().last().map(|turn| turn.id);
        self.update_snapshot(|snapshot| {
            snapshot.stats = stats;
            snapshot.last_turn = last_turn.or(snapshot.last_turn);
            snapshot.phase = SessionPhase::Idle;
            snapshot.current_input = None;
        });
    }

    fn mark_cancelling(&self) {
        self.update_snapshot(|snapshot| {
            if let SessionPhase::Running { turn_id, activity } = snapshot.phase {
                snapshot.phase = SessionPhase::Cancelling { turn_id, activity };
            }
        });
    }

    fn emit(&mut self, events: &broadcast::Sender<SessionEvent>, event: SessionEvent) {
        match &event {
            SessionEvent::Started { turn_id, .. } => self.update_snapshot(|snapshot| {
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
            SessionEvent::Finished { .. } | SessionEvent::Discarded { .. } => self.settle(),
            _ => {}
        }
        publish(events, event);
    }

    #[cfg(test)]
    pub(crate) fn new(agent: Agent, runtime: Runtime) -> Self {
        Self::with_identity(agent, runtime, SessionIdentity::root(SessionId::new()))
    }

    pub(crate) fn with_identity(agent: Agent, runtime: Runtime, identity: SessionIdentity) -> Self {
        Self {
            identity,
            agent,
            runtime,
            conversation: Conversation::new(),
            active_steps: Vec::new(),
            snapshot: Arc::new(RwLock::new(Arc::new(SessionSnapshot {
                identity,
                title: None,
                stats: SessionStats::default(),
                last_turn: None,
                queued_turns: 0,
                current_input: None,
                last_result: None,
                phase: SessionPhase::Idle,
                context: None,
            }))),
            writer: None,
            restored_queue: VecDeque::new(),
            pending_messages: HashMap::new(),
            submissions: HashMap::new(),
            next_message_order: 0,
            events: None,
            changes: Arc::new(Notify::new()),
            shutdown: None,
        }
    }

    pub(crate) async fn restore(runtime: Runtime, opened: OpenedSession) -> Result<Self, AshError> {
        let agent = runtime
            .initialize_async(&opened.session.config, opened.session.identity)
            .await?;
        let mut state = Self::with_identity(agent, runtime, opened.session.identity);
        state.update_snapshot(|snapshot| snapshot.title = Some(opened.session.title));
        state.conversation = opened.session.conversation;
        state.update_snapshot(|snapshot| {
            if let Some((id, status)) = opened.session.last_turn {
                snapshot.last_turn = Some(id);
                snapshot.last_result = Some(status);
            }
        });
        state.restored_queue = opened
            .session
            .queue
            .into_iter()
            .enumerate()
            .map(|(order, stored)| QueuedMessage {
                accepted: stored.accepted,
                legacy_turn: stored.legacy_turn,
                order,
                completion: None,
                cancellation: CancellationToken::new(),
            })
            .collect();
        state.update_snapshot(|snapshot| {
            snapshot.queued_turns = state.restored_queue.len();
        });
        state.next_message_order = state.restored_queue.len();
        state.submissions = opened.session.submissions;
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
    ) -> Result<(), AshError> {
        let writer = self.writer();
        writer
            .finish_turn(turn.result.clone(), turn.stats, summary.clone())
            .await?;
        self.update_snapshot(|snapshot| snapshot.last_result = Some((&turn.result).into()));
        self.conversation.push(turn, summary);
        Ok(())
    }

    async fn commit_step(&mut self, step: Arc<Step>) -> Result<(), AshError> {
        let mut candidate = self.agent.clone();
        candidate.apply_step(&step)?;
        let mut consumed = Vec::new();
        let mut receipts = Vec::new();
        for output in step
            .tool_calls()
            .filter_map(|call| call.result.as_ref().ok())
        {
            if let Some(receipt) = output.inbox_receipt {
                if receipts.contains(&receipt) {
                    return Err(AshError::Config("duplicate inbox receipt".into()));
                }
                let batch = self
                    .pending_messages
                    .get(&receipt)
                    .ok_or_else(|| AshError::Config("unknown inbox receipt".into()))?;
                if !batch
                    .iter()
                    .map(|entry| &entry.accepted.message)
                    .eq(output.messages.iter())
                {
                    return Err(AshError::Config(
                        "tool result changed reserved inbox messages".into(),
                    ));
                }
                consumed.extend(batch.iter().map(|entry| entry.accepted.id));
                receipts.push(receipt);
            } else if !output.messages.is_empty() {
                return Err(AshError::Config(
                    "received messages require an inbox reservation".into(),
                ));
            }
        }
        self.writer()
            .commit_inbox_step(Arc::clone(&step), consumed)
            .await?;
        for receipt in receipts {
            if let Some(batch) = self.pending_messages.remove(&receipt) {
                for entry in batch {
                    if let Some(reply) = entry.completion {
                        let _ = reply.send(Err(SessionError::MessageConsumed.into()));
                    }
                }
            }
        }
        self.active_steps.push(step);
        self.agent = candidate;
        Ok(())
    }

    fn rollback_messages(&mut self, queue: &mut VecDeque<QueuedMessage>) {
        let mut restored = queue
            .drain(..)
            .chain(self.pending_messages.drain().flat_map(|(_, batch)| batch))
            .collect::<Vec<_>>();
        restored.sort_by_key(|entry| entry.order);
        *queue = restored.into();
        self.update_snapshot(|snapshot| snapshot.queued_turns = queue.len());
    }

    async fn finish_compaction(
        &mut self,
        outcome: crate::engine::CompactionOutcome,
    ) -> Result<bool, AshError> {
        let stats = outcome.stats;
        let summary = match outcome.summary {
            Ok(Some(summary)) => summary,
            result => {
                self.record_usage(stats).await?;
                return result.map(|_| false);
            }
        };
        let request = ash_core::ModelRequest {
            model: self.agent.model().clone(),
            session_id: Some(self.identity.root_id()),
            system: self.agent.system_prompt(),
            context: self.conversation.context(),
            tools: self.agent.tool_definitions(),
            max_tokens: None,
        };
        if crate::engine::smaller_summary_context(
            self.runtime.model_handle().as_ref(),
            &request,
            &summary,
        )
        .is_none()
        {
            self.record_usage(stats).await?;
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
        Ok(true)
    }

    async fn record_usage(&mut self, stats: TurnStats) -> Result<(), AshError> {
        if stats != TurnStats::default() {
            self.writer().record_usage(stats).await?;
            self.conversation.record_usage(stats);
        }
        Ok(())
    }

    fn undo(&self) -> Result<Option<ForkPlan>, AshError> {
        if !self.identity.is_root() {
            return Err(SessionError::ChildSession.into());
        }
        match self.conversation.turns().last() {
            Some(last) => self.fork_at(last.id),
            None => Ok(None),
        }
    }

    fn fork_at(&self, turn_id: TurnId) -> Result<Option<ForkPlan>, AshError> {
        if !self.identity.is_root() {
            return Err(SessionError::ChildSession.into());
        }
        Ok(self
            .conversation
            .before(turn_id)
            .map(|(conversation, input)| ForkPlan {
                config: self.agent.config(),
                runtime: self.runtime.clone(),
                conversation,
                input,
            }))
    }

    fn writer(&mut self) -> &mut SessionWriter {
        let title = self.snapshot().title.clone();
        self.writer.get_or_insert_with(|| {
            self.runtime
                .session_store()
                .new_writer(self.identity, self.agent.config(), title)
        })
    }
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
    use ash_core::SessionOutput;
    use std::{
        collections::VecDeque,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Mutex as StdMutex,
        },
    };

    use ash_core::{
        define_tool, ModelClient, ModelEvent, ModelId, ModelRequest, ModelStream, ProtocolError,
        StopReason, TurnStats,
    };
    use futures::StreamExt;
    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn fork_and_undo_leave_source_responsive_during_initialization_and_activation() {
        use std::sync::atomic::AtomicBool;
        use std::time::Duration;
        for undo in [false, true] {
            let directory = TempDir::new().unwrap();
            let pause = Arc::new(AtomicBool::new(false));
            let initializing = Arc::new(Notify::new());
            let activating = Arc::new(Notify::new());
            let activated = Arc::new(Notify::new());
            let (release_init, receiver) = std::sync::mpsc::channel();
            let receiver = StdMutex::new(receiver);
            let init_pause = Arc::clone(&pause);
            let init_started = Arc::clone(&initializing);
            let runtime = Runtime::new(
                Arc::new(MockModel::new([response("one"), response("two")])),
                directory.path(),
                move |config, _| {
                    if init_pause.load(Ordering::SeqCst) {
                        init_started.notify_one();
                        receiver
                            .lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(5))
                            .unwrap();
                    }
                    Agent::new(config.model.clone(), Vec::new()).configure(config)
                },
            );
            let activation_pause = Arc::clone(&pause);
            let activation_started = Arc::clone(&activating);
            let activation_release = Arc::clone(&activated);
            let runtime = runtime.with_activation(move |_| {
                let paused = activation_pause.load(Ordering::SeqCst);
                let started = Arc::clone(&activation_started);
                let release = Arc::clone(&activation_release);
                Box::pin(async move {
                    if paused {
                        started.notify_one();
                        release.notified().await;
                    }
                    Ok(())
                })
            });
            let source = runtime.start_async(&agent().config()).await.unwrap();
            source.submit("first").await.unwrap().wait().await.unwrap();
            let selected = source.submit("second").await.unwrap().wait().await.unwrap();
            pause.store(true, Ordering::SeqCst);
            let original = source.clone();
            let operation = tokio::spawn(async move {
                if undo {
                    original.undo().await
                } else {
                    original.fork_at(selected.id).await
                }
            });
            tokio::time::timeout(Duration::from_secs(2), initializing.notified())
                .await
                .unwrap();
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(1), source.history())
                    .await
                    .unwrap()
                    .unwrap()
                    .conversation
                    .turns()
                    .len(),
                2
            );
            tokio::time::timeout(Duration::from_secs(1), source.cancel_current())
                .await
                .unwrap()
                .unwrap();
            release_init.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(2), activating.notified())
                .await
                .unwrap();
            assert!(
                tokio::time::timeout(Duration::from_secs(1), source.history())
                    .await
                    .unwrap()
                    .is_ok()
            );
            tokio::time::timeout(Duration::from_secs(1), source.close())
                .await
                .unwrap()
                .unwrap();
            activated.notify_one();
            let fork = operation.await.unwrap().unwrap().unwrap();
            assert_eq!(
                fork.session
                    .history()
                    .await
                    .unwrap()
                    .conversation
                    .turns()
                    .len(),
                1
            );
            fork.session.close().await.unwrap();
        }
    }

    #[tokio::test]
    async fn failed_fork_and_undo_activation_remove_the_seeded_journal() {
        use std::sync::atomic::AtomicBool;
        let directory = TempDir::new().unwrap();
        let fail = Arc::new(AtomicBool::new(false));
        let activation_fail = Arc::clone(&fail);
        let runtime = runtime(
            Arc::new(MockModel::new([response("one"), response("two")])),
            &directory,
        )
        .with_activation(move |_| {
            let failed = activation_fail.load(Ordering::SeqCst);
            Box::pin(async move {
                if failed {
                    Err(AshError::Config("activation failed".into()))
                } else {
                    Ok(())
                }
            })
        });
        let source = runtime.start_async(&agent().config()).await.unwrap();
        source.submit("first").await.unwrap().wait().await.unwrap();
        let selected = source.submit("second").await.unwrap().wait().await.unwrap();
        let corrupt_path = directory.path().join(format!("{}.jsonl", SessionId::new()));
        std::fs::write(&corrupt_path, "corrupt journal\n").unwrap();
        fail.store(true, Ordering::SeqCst);
        for undo in [false, true] {
            let result = if undo {
                source.undo().await
            } else {
                source.fork_at(selected.id).await
            };
            assert!(matches!(result, Err(AshError::Config(error)) if error == "activation failed"));
            let roots = runtime.list_sessions(None).await.unwrap();
            assert_eq!(roots.len(), 1);
            assert_eq!(roots[0].session_id, source.id());
            assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
            assert_eq!(
                std::fs::read_to_string(&corrupt_path).unwrap(),
                "corrupt journal\n"
            );
            assert_eq!(
                source.history().await.unwrap().conversation.turns().len(),
                2
            );
        }
        source.close().await.unwrap();
    }

    #[tokio::test]
    async fn failed_manual_compaction_keeps_usage_after_reopening() {
        let rejected = [
            vec![
                ModelEvent::Text("partial".into()),
                ModelEvent::Stop(StopReason::MaxTokens),
            ],
            vec![ModelEvent::Text("partial".into())],
            vec![
                ModelEvent::Text("  ".into()),
                ModelEvent::Stop(StopReason::EndTurn),
            ],
            vec![
                ModelEvent::ToolCall {
                    id: ash_core::ToolCallId::new(),
                    name: "read".into(),
                    arguments: "{}".into(),
                },
                ModelEvent::Stop(StopReason::EndTurn),
            ],
        ];
        for mut events in rejected {
            events.insert(
                0,
                ModelEvent::Usage {
                    input_tokens: 100,
                    output_tokens: 10,
                },
            );
            let directory = TempDir::new().unwrap();
            let runtime = runtime(
                Arc::new(MockModel::new([response("history"), events])),
                &directory,
            );
            let session = runtime.start_async(&agent().config()).await.unwrap();
            session.submit("first").await.unwrap().wait().await.unwrap();
            assert!(session.compact(CancellationToken::new()).await.is_err());
            let history = session.history().await.unwrap();
            assert_eq!(history.conversation.turns().len(), 1);
            assert!(history.conversation.summary().is_none());
            assert_eq!(history.snapshot.stats.usage.input_tokens, 100);
            assert_eq!(history.snapshot.stats.usage.output_tokens, 10);
            assert_eq!(history.snapshot.phase, SessionPhase::Idle);
            session.close().await.unwrap();
            let resumed = runtime.resume(session.id()).await.unwrap().unwrap();
            assert_eq!(resumed.snapshot().stats, history.snapshot.stats);
            resumed.close().await.unwrap();
        }
    }

    #[tokio::test]
    async fn cancelled_manual_compaction_persists_reported_usage() {
        struct CancelSummary {
            token: CancellationToken,
            calls: AtomicUsize,
        }
        impl ash_core::ModelClient for CancelSummary {
            fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
                if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Ok(Box::pin(futures::stream::iter(
                        response("history").into_iter().map(Ok),
                    )));
                }
                let token = self.token.clone();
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
        let token = CancellationToken::new();
        let directory = TempDir::new().unwrap();
        let runtime = runtime(
            Arc::new(CancelSummary {
                token: token.clone(),
                calls: AtomicUsize::new(0),
            }),
            &directory,
        );
        let session = runtime.start_async(&agent().config()).await.unwrap();
        session.submit("first").await.unwrap().wait().await.unwrap();
        assert!(matches!(
            session.compact(token).await,
            Err(AshError::Cancelled)
        ));
        assert_eq!(session.snapshot().phase, SessionPhase::Idle);
        session.close().await.unwrap();
        let resumed = runtime.resume(session.id()).await.unwrap().unwrap();
        assert_eq!(resumed.snapshot().stats.usage.input_tokens, 100);
        assert_eq!(resumed.snapshot().stats.usage.output_tokens, 10);
        assert_eq!(resumed.snapshot().stats.turns, 1);
        resumed.close().await.unwrap();
    }

    #[tokio::test]
    async fn failed_automatic_compaction_persists_usage_in_the_failed_turn() {
        let directory = TempDir::new().unwrap();
        let model = Arc::new(MockModel::new([
            response(&"x".repeat(3200)),
            vec![
                ModelEvent::Usage {
                    input_tokens: 100,
                    output_tokens: 10,
                },
                ModelEvent::Stop(StopReason::MaxTokens),
            ],
        ]));
        let runtime = runtime(model.clone(), &directory);
        let config = agent().with_max_context_tokens(1000).config();
        let session = runtime.start_async(&config).await.unwrap();
        session.submit("first").await.unwrap().wait().await.unwrap();
        let failed = session
            .submit("second")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert!(matches!(failed.result, TurnResult::Failed(_)));
        assert_eq!(failed.stats.input_tokens, 100);
        assert_eq!(failed.stats.output_tokens, 10);
        assert!(model.responses.lock().unwrap().is_empty());
        session.close().await.unwrap();
        let resumed = runtime.resume(session.id()).await.unwrap().unwrap();
        assert_eq!(resumed.snapshot().stats.usage.input_tokens, 100);
        assert_eq!(resumed.snapshot().stats.usage.output_tokens, 10);
        resumed.close().await.unwrap();
    }

    #[tokio::test]
    async fn failed_idle_writes_close_the_actor_and_release_the_journal() {
        for compact in [false, true] {
            let directory = TempDir::new().unwrap();
            let model = Arc::new(MockModel::new([response("summary")]));
            let runtime = runtime(model.clone(), &directory);
            let mut state = SessionActorState::new(agent(), runtime.clone());
            let turn = Arc::new(Turn {
                id: TurnId::new(),
                input: "history".into(),
                steps: Vec::new(),
                result: TurnResult::Stopped(StopReason::EndTurn),
                stats: TurnStats::default(),
            });
            state.conversation.push(turn, None);
            let history = state.conversation.clone();
            state
                .writer()
                .seed(&history, &Input::user("first"))
                .await
                .unwrap();
            state.writer().fail_next_append();
            let session = Session::spawn(state);
            let mut events = session.events();
            let operation = async {
                if compact {
                    session.compact(CancellationToken::new()).await.map(|_| ())
                } else {
                    session.set_model(ModelId::new("other"), 1000).await
                }
            };
            let (result, queued) =
                tokio::join!(operation, session.compact(CancellationToken::new()));
            assert!(matches!(
                queued,
                Err(AshError::Session(SessionError::Closed))
            ));
            assert!(matches!(result, Err(AshError::Storage(_))));
            assert!(
                tokio::time::timeout(std::time::Duration::from_secs(1), events.next())
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(session.snapshot().phase, SessionPhase::Closed);
            assert!(matches!(
                session.compact(CancellationToken::new()).await,
                Err(AshError::Session(SessionError::Closed))
            ));
            assert_eq!(model.responses.lock().unwrap().len(), usize::from(!compact));
            let resumed = runtime.resume(session.id()).await.unwrap().unwrap();
            assert_eq!(
                resumed.configuration().await.unwrap().model,
                agent().model().clone()
            );
            assert_eq!(resumed.snapshot().stats.turns, 1);
            resumed.close().await.unwrap();
        }
    }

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
        assert_eq!(
            session.history().await.unwrap().conversation.turns().len(),
            2
        );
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
        let turn = session.submit("pending").await.unwrap();
        session.history().await.unwrap();
        assert!(matches!(
            session.set_model(ModelId::new("new"), 32000).await,
            Err(AshError::Session(SessionError::Busy))
        ));
        turn.cancel();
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
            if !invalid_tool {
                assert!(state
                    .writer()
                    .start(TurnStart {
                        id: TurnId::new(),
                        input: "activate".into()
                    })
                    .await
                    .is_err());
            }
            assert!(state.commit_step(step).await.is_err());
            assert!(state.agent.tools().next().is_none());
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
        assert!(fork.history().await.unwrap().conversation.turns()[0]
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

    #[tokio::test]
    async fn identical_child_reports_are_accepted_as_independent_turns() {
        let directory = TempDir::new().unwrap();
        let runtime = runtime(
            Arc::new(MockModel::new([response("first"), response("second")])),
            &directory,
        );
        let session = runtime.start(&agent().config()).unwrap();
        let report = SessionInput::ChildResult {
            agent: "worker".into(),
            result: SessionOutput::from_result(
                TurnId::new(),
                &TurnResult::Stopped(StopReason::EndTurn),
                Some("report"),
            ),
        };
        let first = session
            .submit(report.clone())
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        let second = session
            .submit(report.clone())
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(first.input, report);
        assert_eq!(second.input, report);
        session.close_idle().await.unwrap();
        let restored = runtime.resume(session.id()).await.unwrap().unwrap();
        assert_eq!(
            restored.history().await.unwrap().conversation.turns().len(),
            2
        );
        restored.close().await.unwrap();
    }

    #[tokio::test]
    async fn completion_observes_a_durable_turn_before_the_session_settles() {
        let directory = TempDir::new().unwrap();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let release = Arc::clone(&gate);
        let journal_directory = directory.path().to_path_buf();
        let (completed, mut observed) = mpsc::unbounded_channel();
        let runtime = runtime(Arc::new(MockModel::new([response("report")])), &directory)
            .with_completion(move |identity, turn| {
                let completed = completed.clone();
                let gate = Arc::clone(&gate);
                let path = journal_directory.join(format!("{}.jsonl", identity.id()));
                Box::pin(async move {
                    let journal = tokio::fs::read_to_string(path).await.unwrap();
                    let terminal: serde_json::Value =
                        serde_json::from_str(journal.lines().last().unwrap()).unwrap();
                    assert_eq!(terminal["type"], "turn_end");
                    completed.send((identity, turn)).unwrap();
                    gate.acquire().await.unwrap().forget();
                })
            });
        let identity = SessionIdentity::root(SessionId::new()).child();
        let child = runtime.start_at(&agent().config(), identity).unwrap();
        let submission = child.submit("task").await.unwrap();
        let (completed_identity, completed_turn) =
            tokio::time::timeout(std::time::Duration::from_secs(2), observed.recv())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(completed_identity, identity);
        let turn_id = completed_turn.id;
        assert_eq!(completed_turn.visible_text().as_deref(), Some("report"));
        let snapshot = child.snapshot();
        assert!(
            matches!(snapshot.phase, SessionPhase::Running { turn_id: current, .. } if current == turn_id)
        );
        assert_eq!(snapshot.stats.turns, 0);
        assert_eq!(snapshot.current_input.as_ref().unwrap().id, turn_id);
        release.add_permits(1);
        assert_eq!(submission.wait().await.unwrap(), completed_turn);
        assert_eq!(child.snapshot().phase, SessionPhase::Idle);
        child.close().await.unwrap();
        let restored = runtime
            .restore_children(&[identity])
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(restored.snapshot().stats.turns, 1);
        assert!(
            observed.try_recv().is_err(),
            "restoring completed turns must not replay callbacks"
        );
        restored.close().await.unwrap();
    }

    #[tokio::test]
    async fn yield_commits_all_tools_and_next_input_runs_a_separate_turn() {
        let directory = TempDir::new().unwrap();
        let wait = define_tool("wait", "yield", |_, _: serde_json::Value| async {
            Ok::<_, ash_core::ToolError>(ash_core::ToolOutput {
                text: "yielded".into(),
                turn_control: ash_core::TurnControl::Yield,
                ..Default::default()
            })
        })
        .unwrap();
        let work = define_tool("work", "work", |_, _: serde_json::Value| async {
            Ok::<_, ash_core::ToolError>("work completed")
        })
        .unwrap();
        let calls = ["wait", "work"].map(|name| ModelEvent::ToolCall {
            id: ash_core::ToolCallId::from_provider(name),
            name: name.into(),
            arguments: "{}".into(),
        });
        let model = Arc::new(MockModel::new([
            calls
                .into_iter()
                .chain([ModelEvent::Stop(StopReason::EndTurn)])
                .collect(),
            response("next input handled"),
        ]));
        let runtime = Runtime::new(model.clone(), directory.path(), move |config, _| {
            Agent::new(config.model.clone(), vec![wait.clone(), work.clone()]).configure(config)
        });
        let session = runtime.start(&agent().config()).unwrap();
        let first = session.submit("delegate").await.unwrap();
        let first_id = first.id();
        let next = session.submit("report").await.unwrap();
        assert_ne!(first_id, next.id());
        let yielded = first.wait().await.unwrap();
        assert_eq!(yielded.result, TurnResult::Yielded);
        assert_eq!(yielded.tool_calls().count(), 2);
        assert!(yielded.tool_calls().all(|call| call.result.is_ok()));
        assert_eq!(
            next.wait().await.unwrap().visible_text().as_deref(),
            Some("next input handled")
        );
        assert!(model.responses.lock().unwrap().is_empty());
        session.close().await.unwrap();
        let resumed = runtime.resume(session.id()).await.unwrap().unwrap();
        let history = resumed.history().await.unwrap();
        assert_eq!(history.conversation.turns()[0].result, TurnResult::Yielded);
        assert_eq!(history.conversation.turns().len(), 2);
        resumed.close().await.unwrap();
    }

    #[tokio::test]
    async fn child_restore_failure_releases_writers_without_starting_prepared_queues() {
        let directory = TempDir::new().unwrap();
        let model = Arc::new(MockModel::new([response("done")]));
        let runtime = runtime(model.clone(), &directory);
        let identity = SessionIdentity::root(SessionId::new()).child();
        let mut writer = runtime
            .session_store()
            .new_writer(identity, agent().config(), None);
        writer
            .accept(AcceptedInput {
                id: TurnId::new(),
                input: "queued".into(),
            })
            .await
            .unwrap();
        drop(writer);
        assert!(runtime
            .restore_children(&[identity, SessionIdentity::root(identity.root_id()).child()])
            .await
            .is_err());
        assert_eq!(model.responses.lock().unwrap().len(), 1);
        let child = runtime
            .restore_children(&[identity])
            .await
            .unwrap()
            .pop()
            .unwrap();
        let changes = child.changes();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let changed = changes.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if child.snapshot().stats.turns == 1 {
                    break;
                }
                changed.await;
            }
        })
        .await
        .unwrap();
        assert_eq!(child.snapshot().stats.turns, 1);
        assert!(model.responses.lock().unwrap().is_empty());
        child.close().await.unwrap();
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

    fn initialize(config: &AgentConfig, _: SessionIdentity) -> Result<Agent, AshError> {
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
            assert!(matches!(events.first(), Some(SessionEvent::Started { .. })));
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
        let second = session.submit("queued").await;
        let accepted = second.is_ok();
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            assert!(matches!(
                first.wait().await,
                Err(AshError::Session(SessionError::Closed))
            ));
            match second {
                Ok(second) => assert!(matches!(
                    second.wait().await,
                    Err(AshError::Session(SessionError::Closed))
                )),
                Err(error) => assert!(matches!(error, AshError::Session(SessionError::Closed))),
            }
            events.map(Result::unwrap).collect::<Vec<_>>().await;
        })
        .await
        .unwrap();
        assert_eq!(session.snapshot().phase, SessionPhase::Closed);
        assert_eq!(session.snapshot().queued_turns, usize::from(accepted));
        assert!(matches!(
            session.submit("later").await,
            Err(AshError::Session(SessionError::Closed))
        ));
    }

    #[test]
    fn cancelling_preserves_activity_and_accepts_its_final_update() {
        let directory = TempDir::new().unwrap();
        let mut state =
            SessionActorState::new(agent(), runtime(Arc::new(PendingModel), &directory));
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
        state.emit(
            &events,
            SessionEvent::Started {
                turn_id,
                input: Arc::new("question".into()),
            },
        );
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
    async fn unbounded_inbox_retains_all_accepted_inputs_and_remains_cancellable() {
        let directory = TempDir::new().unwrap();
        let session = runtime(Arc::new(PendingModel), &directory)
            .start(&agent().config())
            .unwrap();
        let mut inputs = Vec::new();
        for index in 0..130 {
            inputs.push(session.submit(format!("turn {index}")).await.unwrap());
        }
        assert_eq!(session.snapshot().queued_turns, 129);
        session.cancel_current().await.unwrap();
        assert_eq!(
            inputs.remove(0).wait().await.unwrap().result,
            TurnResult::Cancelled
        );
        session.close().await.unwrap();
        assert!(session.is_closed());
    }

    #[tokio::test]
    async fn cancelled_manual_compaction_preserves_history_and_releases_the_actor() {
        let directory = TempDir::new().unwrap();
        let runtime = runtime(Arc::new(PendingModel), &directory);
        let mut state = SessionActorState::new(agent(), runtime);
        state.conversation.push(
            Arc::new(Turn {
                id: TurnId::new(),
                input: Input::user("history").into(),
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
        let task = tokio::spawn(async move { running.compact(token).await });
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
        let conversation = session.history().await.unwrap().conversation;
        assert_eq!(conversation.turns().len(), 1);
        assert!(conversation.summary().is_none());
        assert_eq!(session.snapshot().phase, SessionPhase::Idle);
    }

    #[tokio::test]
    async fn accepted_compaction_survives_caller_disconnect_until_explicit_cancellation() {
        let directory = TempDir::new().unwrap();
        let runtime = runtime(Arc::new(PendingModel), &directory);
        let mut state = SessionActorState::new(agent(), runtime);
        state.conversation.push(
            Arc::new(Turn {
                id: TurnId::new(),
                input: "history".into(),
                steps: Vec::new(),
                result: TurnResult::Stopped(StopReason::EndTurn),
                stats: Default::default(),
            }),
            None,
        );
        let session = Session::spawn(state);
        let running = session.clone();
        let caller = tokio::spawn(async move { running.compact(CancellationToken::new()).await });
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while session.snapshot().phase != SessionPhase::Compacting {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        caller.abort();
        let _ = caller.await;
        let history = session.history().await.unwrap();
        assert_eq!(history.snapshot.phase, SessionPhase::Compacting);
        assert_eq!(history.conversation.turns().len(), 1);
        session.cancel_current().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if session.history().await.unwrap().snapshot.phase == SessionPhase::Idle {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn manual_compaction_serves_history_and_can_be_cancelled_or_closed() {
        for close in [false, true] {
            let directory = TempDir::new().unwrap();
            let runtime = runtime(Arc::new(PendingModel), &directory);
            let mut state = SessionActorState::new(agent(), runtime);
            state.conversation.push(
                Arc::new(Turn {
                    id: TurnId::new(),
                    input: "history".into(),
                    steps: Vec::new(),
                    result: TurnResult::Stopped(StopReason::EndTurn),
                    stats: Default::default(),
                }),
                None,
            );
            let session = Session::spawn(state);
            let running = session.clone();
            let operation =
                tokio::spawn(async move { running.compact(CancellationToken::new()).await });
            tokio::time::timeout(std::time::Duration::from_secs(1), async {
                while session.snapshot().phase != SessionPhase::Compacting {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let history =
                tokio::time::timeout(std::time::Duration::from_secs(1), session.history())
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(history.conversation.turns().len(), 1);
            if close {
                tokio::time::timeout(std::time::Duration::from_secs(1), session.close())
                    .await
                    .unwrap()
                    .unwrap();
            } else {
                session.cancel_current().await.unwrap();
            }
            assert!(matches!(operation.await.unwrap(), Err(AshError::Cancelled)));
            if !close {
                session.close().await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn history_includes_committed_steps_of_the_running_turn() {
        let directory = TempDir::new().unwrap();
        let tool = define_tool("test", "test", |_, _: serde_json::Value| async {
            Ok("result")
        })
        .unwrap();
        let runtime = Runtime::new(
            Arc::new(StepThenPendingModel {
                calls: AtomicUsize::new(0),
            }),
            directory.path(),
            move |config, _| Agent::new(config.model.clone(), vec![tool.clone()]).configure(config),
        );
        let session = runtime.start_async(&agent().config()).await.unwrap();
        let submission = session.submit("task").await.unwrap();
        let history = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                let history = session.history().await.unwrap();
                if history
                    .active
                    .as_ref()
                    .is_some_and(|active| !active.steps.is_empty())
                {
                    break history;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let active = history.active.unwrap();
        assert_eq!(active.input.input.text(), "task");
        assert_eq!(
            active.steps[0]
                .tool_calls()
                .next()
                .unwrap()
                .result
                .as_ref()
                .unwrap()
                .text,
            "result"
        );
        submission.cancel();
        let completed = submission.wait().await.unwrap();
        assert!(Arc::ptr_eq(&active.steps[0], &completed.steps[0]));
        assert!(session.history().await.unwrap().active.is_none());
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn terminal_stop_completes_without_waiting_for_stream_eof() {
        struct StopThenPending;
        impl ModelClient for StopThenPending {
            fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
                Ok(Box::pin(
                    futures::stream::iter(response("done").into_iter().map(Ok))
                        .chain(futures::stream::pending()),
                ))
            }
        }
        let directory = TempDir::new().unwrap();
        let session = runtime(Arc::new(StopThenPending), &directory)
            .start_async(&agent().config())
            .await
            .unwrap();
        let completed = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            session.submit("hello").await.unwrap().wait(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(completed.result, TurnResult::Stopped(StopReason::EndTurn));
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn protocol_estimate_allows_a_signed_reasoning_tool_continuation() {
        struct ReasoningModel {
            adapter: Arc<dyn ModelClient>,
            calls: AtomicUsize,
        }
        impl ModelClient for ReasoningModel {
            fn estimate_request_tokens(
                &self,
                request: ash_core::ModelRequestRef<'_>,
            ) -> Option<usize> {
                self.adapter.estimate_request_tokens(request)
            }

            fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
                let events = if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    vec![
                        ModelEvent::Reasoning("x".repeat(8192)),
                        ModelEvent::Continuation(ash_core::Continuation {
                            protocol: "anthropic".into(),
                            model: request.model.to_string(),
                            data: serde_json::json!({
                                "type": "thinking", "thinking": "x".repeat(8192), "signature": "sig",
                            }),
                        }),
                        ModelEvent::ToolCall {
                            id: Default::default(),
                            name: "read".into(),
                            arguments: "{}".into(),
                        },
                        ModelEvent::Stop(StopReason::EndTurn),
                    ]
                } else {
                    response("done")
                };
                Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
            }
        }
        let directory = TempDir::new().unwrap();
        let model = Arc::new(ReasoningModel {
            adapter: ash_protocol::create_adapter(ash_protocol::ProviderConfig {
                protocol: ash_protocol::Protocol::AnthropicMessages,
                api_key: "test-key".into(),
                base_url: None,
                model_config: Default::default(),
            }),
            calls: AtomicUsize::new(0),
        });
        let tool =
            define_tool("read", "read", |_, _: serde_json::Value| async { Ok("ok") }).unwrap();
        let runtime = Runtime::new(model.clone(), directory.path(), move |config, _| {
            Agent::new(config.model.clone(), vec![tool.clone()]).configure(config)
        });
        let session = runtime
            .start_async(&agent().with_max_context_tokens(4096).config())
            .await
            .unwrap();
        let turn = session.submit("task").await.unwrap().wait().await.unwrap();
        assert_eq!(turn.result, TurnResult::Stopped(StopReason::EndTurn));
        assert_eq!(model.calls.load(Ordering::SeqCst), 2);
        assert_eq!(turn.steps.len(), 2);
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn rejects_an_over_budget_tool_continuation_without_calling_the_model() {
        struct LargeOutputModel(AtomicUsize);
        impl ModelClient for LargeOutputModel {
            fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
                assert_eq!(self.0.fetch_add(1, Ordering::SeqCst), 0);
                Ok(Box::pin(futures::stream::iter([
                    Ok(ModelEvent::ToolCall {
                        id: Default::default(),
                        name: "large".into(),
                        arguments: "{}".into(),
                    }),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ])))
            }
        }
        let directory = TempDir::new().unwrap();
        let tool = define_tool("large", "large output", |_, _: serde_json::Value| async {
            Ok("x".repeat(8192))
        })
        .unwrap();
        let runtime = Runtime::new(
            Arc::new(LargeOutputModel(AtomicUsize::new(0))),
            directory.path(),
            move |config, _| Agent::new(config.model.clone(), vec![tool.clone()]).configure(config),
        );
        let config = agent().with_max_context_tokens(1024).config();
        let session = runtime.start_async(&config).await.unwrap();
        let completed = session.submit("hello").await.unwrap().wait().await.unwrap();
        assert!(
            matches!(&completed.result, TurnResult::Failed(error) if error.starts_with("config:") && error.contains("exceeds"))
        );
        assert_eq!(completed.steps.len(), 1);
        session.close().await.unwrap();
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
        assert!(session.compact(CancellationToken::new()).await.unwrap());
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
        assert!(!session.compact(CancellationToken::new()).await.unwrap());
        let expected = session.snapshot().stats;
        assert_eq!(expected.usage.input_tokens, 130);
        assert_eq!(expected.usage.output_tokens, 15);
        assert_eq!(expected.turns, 2);
        assert_eq!(
            session.history().await.unwrap().conversation.turns().len(),
            1
        );

        session.close().await.unwrap();
        let resumed = runtime.resume(id).await.unwrap().unwrap();
        assert_eq!(resumed.snapshot().stats, expected);
        assert_eq!(
            resumed.history().await.unwrap().conversation.turns().len(),
            1
        );
    }

    #[tokio::test]
    async fn dropping_manual_compaction_cancels_the_model_wait() {
        let directory = TempDir::new().unwrap();
        let runtime = runtime(Arc::new(PendingModel), &directory);
        let mut state = SessionActorState::new(agent(), runtime);
        state.conversation.push(
            Arc::new(Turn {
                id: TurnId::new(),
                input: Input::user("history").into(),
                steps: Vec::new(),
                result: TurnResult::Stopped(StopReason::EndTurn),
                stats: Default::default(),
            }),
            None,
        );
        let session = Session::spawn(state);
        assert!(tokio::time::timeout(
            std::time::Duration::from_millis(10),
            session.compact(CancellationToken::new())
        )
        .await
        .is_err());
        let conversation =
            tokio::time::timeout(std::time::Duration::from_secs(1), session.history())
                .await
                .unwrap()
                .unwrap()
                .conversation;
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
        assert_eq!(
            fork.session
                .history()
                .await
                .unwrap()
                .conversation
                .turns()
                .len(),
            1
        );
        assert_eq!(
            session.history().await.unwrap().conversation.turns().len(),
            2
        );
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
            .history()
            .await
            .unwrap()
            .conversation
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
            input: Input::user("selected").into(),
            steps: Vec::new(),
            result: TurnResult::Stopped(StopReason::EndTurn),
            stats: TurnStats::default(),
        });
        state.conversation.push(Arc::clone(&selected), None);

        let (fork, input) = state
            .fork_at(selected.id)
            .unwrap()
            .unwrap()
            .prepare(SessionIdentity::root(SessionId::new()))
            .await
            .unwrap();
        let fork_id = fork.identity.id();

        assert_eq!(input, selected.input.input());
        assert_eq!(fork.conversation.summary(), Some("older turns"));
        assert!(fork.conversation.turns().is_empty());
        drop(fork);

        let stored = state
            .runtime
            .session_store()
            .load(fork_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.conversation.summary(), Some("older turns"));
        assert!(stored.conversation.turns().is_empty());
    }

    #[tokio::test]
    async fn child_sessions_reject_fork_and_undo_even_when_empty() {
        let directory = TempDir::new().unwrap();
        let runtime = runtime(Arc::new(MockModel::new([])), &directory);
        let child = runtime
            .start_at(
                &agent().config(),
                SessionIdentity::root(SessionId::new()).child(),
            )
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
    async fn cancellation_without_tools_is_durable_and_does_not_close_the_session() {
        let directory = TempDir::new().unwrap();
        let runtime = runtime(Arc::new(PendingModel), &directory);
        let session = runtime.start(&agent().config()).unwrap();
        let handle = session.submit("cancel me").await.unwrap();
        session.history().await.unwrap();
        session.cancel_current().await.unwrap();
        let turn = handle.wait().await.unwrap();
        assert_eq!(turn.result, TurnResult::Cancelled);
        assert_eq!(
            session.history().await.unwrap().conversation.turns().len(),
            1
        );
        assert_eq!(session.snapshot().phase, SessionPhase::Idle);
        session.close().await.unwrap();
        let restored = runtime.resume(session.id()).await.unwrap().unwrap();
        assert_eq!(
            restored.history().await.unwrap().conversation.turns()[0].result,
            TurnResult::Cancelled
        );
        restored.close().await.unwrap();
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
        assert!(session
            .history()
            .await
            .unwrap()
            .conversation
            .turns()
            .is_empty());
        assert_eq!(session.snapshot().queued_turns, 1);
        assert!(matches!(
            session.snapshot().phase,
            SessionPhase::Running { .. }
        ));
        assert!(matches!(
            session.undo().await,
            Err(AshError::Session(SessionError::Busy))
        ));
        assert!(matches!(
            session
                .fork_at(session.snapshot().phase.current_turn().unwrap().0)
                .await,
            Err(AshError::Session(SessionError::Busy))
        ));
        assert!(matches!(
            session.compact(CancellationToken::new()).await,
            Err(AshError::Session(SessionError::Busy))
        ));

        first.cancel();
        let first = first.wait().await.unwrap();
        second.wait().await.unwrap();

        assert_eq!(first.result, TurnResult::Cancelled);
        let conversation = session.history().await.unwrap().conversation;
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
        assert_eq!(
            types,
            ["init", "message_accepted", "message_start", "inbox_step"]
        );

        handle.cancel();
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

#[cfg(test)]
mod inbox_tests {
    use super::*;
    use ash_core::{
        AgentSender, Content, Item, ModelClient, ModelEvent, ModelRequest, ModelStream,
        ProtocolError, StopReason, ToolCall, ToolCallId,
    };

    struct Model;
    impl ModelClient for Model {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text("done".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }

    fn runtime(directory: &std::path::Path) -> Runtime {
        Runtime::new(Arc::new(Model), directory, |config, _| {
            Agent::new(config.model.clone(), Vec::new()).configure(config)
        })
    }

    fn from_agent(id: SessionId, text: &str) -> SessionInput {
        SessionInput::Agent {
            sender: AgentSender {
                session_id: id,
                name: "worker".into(),
            },
            input: text.into(),
        }
    }

    async fn accept(
        state: &mut SessionActorState,
        queue: &mut VecDeque<QueuedMessage>,
        message: SessionInput,
    ) -> MessageId {
        let (reply, result) = oneshot::channel();
        accept_input(
            state,
            queue,
            None,
            QueuedMessage {
                accepted: AcceptedMessage {
                    id: MessageId::new(),
                    message,
                    submission_id: None,
                },
                legacy_turn: None,
                order: 0,
                cancellation: CancellationToken::new(),
                completion: None,
            },
            reply,
        )
        .await;
        result.await.unwrap().unwrap()
    }

    async fn active(directory: &std::path::Path) -> (SessionActorState, VecDeque<QueuedMessage>) {
        let agent = Agent::new(ash_core::ModelId::new("test"), Vec::new());
        let mut state = SessionActorState::new(agent, runtime(directory));
        let mut queue = VecDeque::new();
        accept(&mut state, &mut queue, "main".into()).await;
        let input = queue.pop_front().unwrap().accepted;
        let id = TurnId::new();
        state.writer().start_message(id, &input).await.unwrap();
        state.update_snapshot(|snapshot| {
            snapshot.phase = SessionPhase::Running {
                turn_id: id,
                activity: TurnActivity::default(),
            };
            snapshot.queued_turns = 0;
        });
        (state, queue)
    }

    async fn take(
        state: &mut SessionActorState,
        queue: &mut VecDeque<QueuedMessage>,
        targets: Vec<SessionId>,
    ) -> ToolOutput {
        let (reply, result) = oneshot::channel();
        dispatch_command(
            Command::Drain { targets, reply },
            state,
            queue,
            Some(&CancellationToken::new()),
        )
        .await;
        result.await.unwrap().unwrap()
    }

    fn step(outputs: Vec<ToolOutput>) -> Arc<Step> {
        Arc::new(Step {
            items: outputs
                .into_iter()
                .map(|output| {
                    Item::ToolCall(ToolCall {
                        id: ToolCallId::new(),
                        name: "wait_agent".into(),
                        arguments: serde_json::json!({}),
                        result: Ok(output),
                    })
                })
                .collect(),
        })
    }

    #[tokio::test]
    async fn targeted_batch_keeps_sources_images_and_unselected_queue_order_after_restore() {
        let directory = tempfile::tempdir().unwrap();
        let (mut state, mut queue) = active(directory.path()).await;
        let a = SessionId::new();
        let b = SessionId::new();
        let image = Content::Image {
            media_type: "image/png".into(),
            data: vec![1, 2, 3].into(),
        };
        let mut message = from_agent(a, "same");
        if let SessionInput::Agent { input, .. } = &mut message {
            input.content.push(image);
        }
        let selected = vec![
            message.clone(),
            SessionInput::System {
                agent: AgentSender {
                    session_id: a,
                    name: "removed name".into(),
                },
                status: ash_core::ExecutionStatus::Failed,
                diagnostic: "failed".into(),
            },
        ];
        accept(&mut state, &mut queue, "user first".into()).await;
        accept(&mut state, &mut queue, selected[0].clone()).await;
        accept(&mut state, &mut queue, from_agent(b, "other")).await;
        accept(&mut state, &mut queue, selected[1].clone()).await;
        accept(&mut state, &mut queue, "user last".into()).await;
        let output = take(&mut state, &mut queue, vec![a]).await;
        assert_eq!(output.messages, selected);
        let remaining = queue
            .iter()
            .map(|entry| entry.accepted.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            remaining
                .iter()
                .map(|entry| entry.message.text())
                .collect::<Vec<_>>(),
            ["user first", "other", "user last"]
        );
        assert!(take(&mut state, &mut queue, vec![a])
            .await
            .messages
            .is_empty());
        let committed = step(vec![output]);
        state.commit_step(committed.clone()).await.unwrap();
        state.rollback_messages(&mut queue);
        assert_eq!(queue.len(), 3);
        let id = state.identity.id();
        drop(state);
        let opened = runtime(directory.path())
            .session_store()
            .open(id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            opened
                .session
                .queue
                .iter()
                .map(|entry| entry.accepted.clone())
                .collect::<Vec<_>>(),
            remaining
        );
        let restored = opened.session.conversation.turns().last().unwrap();
        assert_eq!(restored.result, TurnResult::Interrupted);
        assert_eq!(
            restored.steps[0]
                .tool_calls()
                .next()
                .unwrap()
                .result
                .as_ref()
                .unwrap()
                .messages,
            selected
        );
    }

    #[tokio::test]
    async fn overlapping_reservations_roll_back_in_original_acceptance_order() {
        let directory = tempfile::tempdir().unwrap();
        let (mut state, mut queue) = active(directory.path()).await;
        let a = SessionId::new();
        let b = SessionId::new();
        for message in [
            from_agent(a, "a1"),
            "user".into(),
            from_agent(b, "b1"),
            from_agent(a, "a2"),
        ] {
            accept(&mut state, &mut queue, message).await;
        }
        let first = take(&mut state, &mut queue, vec![a]).await;
        let second = take(&mut state, &mut queue, vec![a, b]).await;
        assert_eq!(first.messages.len(), 2);
        assert_eq!(second.messages.len(), 1);
        accept(&mut state, &mut queue, "later".into()).await;
        state.rollback_messages(&mut queue);
        assert_eq!(
            queue
                .iter()
                .map(|entry| entry.accepted.message.text())
                .collect::<Vec<_>>(),
            ["a1", "user", "b1", "a2", "later"]
        );
        assert!(state.pending_messages.is_empty());
    }

    #[tokio::test]
    async fn failed_tool_step_restores_reserved_messages_in_memory_and_on_disk() {
        let directory = tempfile::tempdir().unwrap();
        let (mut state, mut queue) = active(directory.path()).await;
        let a = SessionId::new();
        accept(&mut state, &mut queue, "before".into()).await;
        let id = accept(&mut state, &mut queue, from_agent(a, "message")).await;
        accept(&mut state, &mut queue, "after".into()).await;
        let output = take(&mut state, &mut queue, vec![a]).await;
        state.writer().fail_next_append();
        assert!(state.commit_step(step(vec![output])).await.is_err());
        state.rollback_messages(&mut queue);
        assert_eq!(
            queue
                .iter()
                .map(|entry| entry.accepted.message.text())
                .collect::<Vec<_>>(),
            ["before", "message", "after"]
        );
        let session_id = state.identity.id();
        drop(state);
        let stored = runtime(directory.path())
            .session_store()
            .open(session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.session.queue.len(), 3);
        assert_eq!(stored.session.queue[1].accepted.id, id);
    }

    #[tokio::test]
    async fn uncommitted_drain_restores_messages_after_writer_loss() {
        let directory = tempfile::tempdir().unwrap();
        let (mut state, mut queue) = active(directory.path()).await;
        let a = SessionId::new();
        for message in ["before".into(), from_agent(a, "reserved"), "after".into()] {
            accept(&mut state, &mut queue, message).await;
        }
        let _output = take(&mut state, &mut queue, vec![a]).await;
        assert_eq!(queue.len(), 2);
        let id = state.identity.id();
        drop(state);
        let stored = runtime(directory.path())
            .session_store()
            .open(id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            stored
                .session
                .queue
                .iter()
                .map(|entry| entry.accepted.message.text())
                .collect::<Vec<_>>(),
            ["before", "reserved", "after"]
        );
    }

    #[tokio::test]
    async fn duplicate_reservation_and_changed_payload_are_rejected_before_writing() {
        let directory = tempfile::tempdir().unwrap();
        let (mut state, mut queue) = active(directory.path()).await;
        let a = SessionId::new();
        accept(&mut state, &mut queue, from_agent(a, "original")).await;
        let output = take(&mut state, &mut queue, vec![a]).await;
        assert!(state
            .commit_step(step(vec![output.clone(), output.clone()]))
            .await
            .is_err());
        let mut changed = output.clone();
        changed.messages[0] = from_agent(a, "changed");
        assert!(state.commit_step(step(vec![changed])).await.is_err());
        assert!(state.active_steps.is_empty());
        state.commit_step(step(vec![output])).await.unwrap();
        state.rollback_messages(&mut queue);
        assert!(queue.is_empty());
    }

    #[tokio::test]
    async fn replay_rejects_consuming_the_same_message_twice() {
        let directory = tempfile::tempdir().unwrap();
        let (mut state, mut queue) = active(directory.path()).await;
        let a = SessionId::new();
        let id = accept(&mut state, &mut queue, from_agent(a, "original")).await;
        let output = take(&mut state, &mut queue, vec![a]).await;
        let recorded = step(vec![output]);
        state.commit_step(recorded.clone()).await.unwrap();
        // Bypass the actor's reservation validation to exercise corrupt-journal rejection.
        state
            .writer()
            .commit_inbox_step(recorded, vec![id])
            .await
            .unwrap();
        let session_id = state.identity.id();
        drop(state);
        assert!(runtime(directory.path())
            .session_store()
            .open(session_id)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn submission_keys_survive_restart_and_reject_changed_content() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = runtime(directory.path());
        let config = Agent::new(ash_core::ModelId::new("test"), Vec::new()).config();
        let session = runtime.start_async(&config).await.unwrap();
        let key = SubmissionId("request-1".into());
        let (first, second) = tokio::join!(
            session.submit_once(key.clone(), "same"),
            session.submit_once(key.clone(), "same")
        );
        assert_eq!(first.unwrap(), second.unwrap());
        session.history().await.unwrap();
        session.close().await.unwrap();
        let restored = runtime.resume(session.id()).await.unwrap().unwrap();
        let turns = restored.snapshot().stats.turns;
        restored.submit_once(key.clone(), "same").await.unwrap();
        assert_eq!(restored.snapshot().queued_turns, 0);
        assert_eq!(restored.snapshot().stats.turns, turns);
        assert!(restored.submit_once(key, "different").await.is_err());
        restored.close().await.unwrap();
    }

    #[tokio::test]
    async fn actor_observation_covers_subsequent_commits_without_a_subscription_gap() {
        use futures::StreamExt;
        let directory = tempfile::tempdir().unwrap();
        let runtime = runtime(directory.path());
        let session = runtime
            .start_async(&Agent::new(ash_core::ModelId::new("test"), Vec::new()).config())
            .await
            .unwrap();
        let mut observed = session.observe().await.unwrap();
        assert!(observed.history.conversation.turns().is_empty());
        let turn = session.submit("next").await.unwrap().wait().await.unwrap();
        let event = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if let Some(Ok(SessionEvent::Finished { turn, .. })) = observed.events.next().await
                {
                    break turn;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(event.id, turn.id);
        session.close().await.unwrap();
    }
}

#[cfg(test)]
mod inbox_recovery_tests {
    use super::*;

    #[test]
    fn old_agent_identity_and_legacy_reports_remain_readable_without_inferred_senders() {
        let sender = SessionIdentity::root(SessionId::new()).child();
        let legacy =
            serde_json::json!({"source":"agent", "sender":sender, "input":Input::user("old")});
        let message: SessionInput = serde_json::from_value(legacy).unwrap();
        assert_eq!(message.sender_id(), Some(sender.id()));
        let result: SessionInput = serde_json::from_value(serde_json::json!({"source":"child_result", "agent":"same name", "result":{"turn":TurnId::new(), "status":"stopped", "text":"old report"}})).unwrap();
        assert_eq!(result.sender_id(), None);
        assert!(result.display_text().contains("same name"));
    }
}
