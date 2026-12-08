use crate::{
    harness::{
        ExecutionEnvironment, ExecutionHistory, ExecutionRole, PreparedExecution, Resources,
    },
    models::SharedCatalog,
    observation::Observed,
    storage::{self, Result, Store},
    Change, Models, Scope, Session,
};
#[cfg(test)]
use crate::{models::Catalog, AppConfig};
use ash_agent::engine::{self, CommitRequest, Committer, EngineEvent, Events};
use ash_core::{
    AppError, AshError, BranchId, CancellationToken, Item, ItemId, Part, PartBody, PartId,
    ProjectId, SessionId, ToolContext, ToolOutput, Turn, TurnId, TurnKind, TurnResult, TurnState,
    Usage,
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot, OwnedSemaphorePermit, Semaphore},
    task::JoinSet,
    time::Instant,
};

pub(crate) type Reply<T> = oneshot::Sender<Result<T>>;
pub(crate) struct Queued {
    pub command: Command,
    pub _bytes: Option<OwnedSemaphorePermit>,
}
pub(crate) enum Command {
    PromoteInput {
        branch_id: BranchId,
        item_id: ItemId,
        turn_id: TurnId,
        reply: Reply<()>,
    },
    Compact {
        session_id: SessionId,
        expected_revision: u64,
        reply: Reply<()>,
    },
    #[cfg(test)]
    TestFence {
        reply: Reply<()>,
    },
    Shutdown {
        reply: Reply<()>,
    },
    WaitAgent {
        context: ToolContext,
        args: crate::waiting::WaitAgents,
        reply: Reply<ToolOutput>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Receiving {
    Open,
    Closing,
}

fn item_has_output(item: &Item) -> bool {
    match &item.body {
        ash_core::ItemBody::Tool { .. } => true,
        ash_core::ItemBody::Message {
            source: ash_core::MessageSource::Assistant,
            content,
            ..
        } => content.iter().any(|part| match part {
            ash_core::MessageContent::Text { text } => !text.trim().is_empty(),
            ash_core::MessageContent::Image { .. } => true,
        }),
        _ => false,
    }
}

pub(crate) struct ActiveExecution {
    pub turn: Turn,
    pub confirmed: Vec<Item>,
    pub temporary_parts: crate::active_parts::SharedParts,
    published_usage: Usage,
    confirmed_output: bool,
    published_output: bool,
    update_pending: bool,
    pub session: Session,
    pub cancellation: CancellationToken,
    pub task_id: tokio::task::Id,
    pub compact_reply: Option<Reply<()>>,
    pub reservations: SharedReservations,
    pub(crate) promoted: HashSet<ItemId>,
    receipt_ids: HashSet<PartId>,
    receiving: Receiving,
    staged: Option<Arc<[Part]>>,
}
impl ActiveExecution {
    fn live_usage(&self) -> Usage {
        self.temporary_parts.lock().usage
    }
    fn current_step(&self) -> Option<crate::StepPreview> {
        self.temporary_parts
            .lock()
            .parts
            .iter()
            .rev()
            .find_map(crate::StepPreview::from_part)
            .or_else(|| {
                self.confirmed
                    .iter()
                    .rev()
                    .find_map(crate::StepPreview::from_item)
            })
    }
}

fn activity_changed(
    previous: Option<&crate::StepPreview>,
    current: Option<&crate::StepPreview>,
) -> bool {
    match (previous, current) {
        (Some(a), Some(b)) => !a.same_activity(b),
        (None, None) => false,
        _ => true,
    }
}

#[cfg(test)]
fn step_changed(previous: Option<&Part>, current: Option<&Part>) -> bool {
    activity_changed(
        previous.and_then(crate::StepPreview::from_part).as_ref(),
        current.and_then(crate::StepPreview::from_part).as_ref(),
    )
}

/// Build the durable batch from engine-local Parts without persisting receipt markers.
/// Receipt IDs denote input Items; output Part IDs denote independent output Items.
fn confirmation_batch(
    turn: &Turn,
    confirmed: &[Item],
    parts: &[Part],
    usage: Usage,
    reservations: &HashMap<ItemId, Reservation>,
    promoted: &HashSet<ItemId>,
    receipt_ids: &HashSet<PartId>,
) -> Result<(
    storage::transactions::Confirmation,
    HashSet<ItemId>,
    HashSet<PartId>,
)> {
    let expected_next_position = confirmed.last().map_or(0, |item| item.position + 1);
    let mut consume = Vec::new();
    let mut seen = HashSet::new();
    let mut receipt_ids = receipt_ids.clone();
    for part in parts {
        if let PartBody::Received { input_ids } = &part.body {
            for id in input_ids {
                let id = *id;
                let reservation = reservations.get(&id).ok_or(AppError::Conflict)?;
                if reservation.part_id != part.id || reservation.input.id != id || !seen.insert(id)
                {
                    return Err(AppError::Conflict.into());
                }
                consume.push(id);
            }
            if input_ids.is_empty() || !receipt_ids.insert(part.id) {
                return Err(AppError::Conflict.into());
            }
        }
    }
    if !consume.is_empty() && consume.len() != reservations.len() {
        return Err(AppError::Conflict.into());
    }
    let output_start = expected_next_position
        .checked_add(consume.len() as u64)
        .ok_or(AppError::Conflict)?;
    let mut items = Vec::new();
    for part in parts {
        if let PartBody::Output(body) = &part.body {
            let position = output_start
                .checked_add(items.len() as u64)
                .ok_or(AppError::Conflict)?;
            items.push(Item {
                id: ItemId::from(uuid::Uuid::from(part.id)),
                session_id: turn.session_id,
                turn_id: turn.id,
                position,
                body: body.clone(),
                provider: part.provider.clone(),
            });
        }
    }
    let pinned = consume
        .iter()
        .copied()
        .filter(|id| promoted.contains(id))
        .collect();
    Ok((
        storage::transactions::Confirmation {
            expected_next_position,
            items,
            consume,
            accept_initial: false,
            usage,
        },
        pinned,
        receipt_ids,
    ))
}

pub(crate) type SharedReservations = Arc<parking_lot::Mutex<HashMap<ItemId, Reservation>>>;

/// An input reserved by the ActiveExecution that owns this record.
pub(crate) struct Reservation {
    pub part_id: PartId,
    pub input: Arc<Item>,
}

pub(crate) struct Runtime {
    pub store: Store,
    pub resources: Arc<Resources>,
    pub(crate) catalog: SharedCatalog,
    pub active: HashMap<SessionId, ActiveExecution>,
    dispatch_targets: HashSet<SessionId>,
    claiming: HashSet<SessionId>,
    claim_dirty: HashSet<SessionId>,
    claims: JoinSet<(SessionId, Result<Option<storage::DispatchClaim>>)>,
    scan_dispatch: bool,
    dispatch_at_capacity: bool,
    pub(crate) bot_schedules: crate::schedules::ScheduleRuns,
    pub stopping: HashMap<SessionId, Vec<Reply<()>>>,
    pub host_waits: Vec<crate::waiting::HostWait>,
    pub agent_waits: Vec<crate::waiting::AgentWait>,
    tasks: JoinSet<engine::ExecutionOutcome>,
    events: engine::Sender,
    event_receiver: engine::Receiver,
    next_message_update: Option<Instant>,
    limits: engine::Limits,
    shutting_down: bool,
    shutdown_reply: Option<Reply<()>>,
    settle_pending: bool,
}
impl Runtime {
    pub fn new(store: Store, resources: Arc<Resources>, catalog: SharedCatalog) -> Self {
        let (events, event_receiver) = engine::channel(64);
        Self {
            store,
            resources,
            catalog,
            active: HashMap::new(),
            dispatch_targets: HashSet::new(),
            claiming: HashSet::new(),
            claim_dirty: HashSet::new(),
            claims: JoinSet::new(),
            scan_dispatch: true,
            dispatch_at_capacity: false,
            bot_schedules: crate::schedules::ScheduleRuns::default(),
            stopping: HashMap::new(),
            host_waits: Vec::new(),
            agent_waits: Vec::new(),
            tasks: JoinSet::new(),
            events,
            event_receiver,
            next_message_update: None,
            limits: engine::Limits {
                models: Arc::new(Semaphore::new(8)),
                tools: Arc::new(Semaphore::new(16)),
            },
            shutting_down: false,
            shutdown_reply: None,
            settle_pending: false,
        }
    }
    pub async fn run(
        mut self,
        mut commands: mpsc::Receiver<Queued>,
        mut controls: mpsc::Receiver<Queued>,
    ) -> Result<()> {
        let result = async {
            if !self.shutting_down {
                self.store.recover_bot_schedules().await?;
            }
            self.drive(&mut commands, &mut controls).await
        }
        .await;
        self.begin_shutdown(None);
        commands.close();
        controls.close();
        // Drop undispatched payloads; request maps their closed replies to StorageUnavailable.
        drop(commands);
        drop(controls);
        while let Some(result) = self.claims.join_next().await {
            if let Ok((id, claim)) = result {
                let _ = self.finish_claim(id, claim).await;
            }
        }
        while !self.tasks.is_empty() {
            tokio::select! {
                _ = self.tasks.join_next() => {},
                event = self.event_receiver.recv() => {
                    if let Some(EngineEvent::Commit(request)) = event {
                        let _ = request.reply.send(Err(AppError::StorageUnavailable.into()));
                    }
                },
            }
        }
        while self.bot_schedules.join().await.is_some() {}
        #[cfg(target_os = "linux")]
        if !crate::agent_terminal::wait_cleanup(self.store.agent_terminals.cancel_all()).await {
            tracing::warn!("private terminal cleanup is still in progress during shutdown");
        }
        self.store.observers.lock().shutdown();
        self.resources.close().await;
        let _model_save = self.store.model_save.lock().await;
        let closed = self.store.close().await;
        if let Some(reply) = self.shutdown_reply.take() {
            let _ = reply.send(if result.is_ok() && closed.is_ok() {
                Ok(())
            } else {
                Err(AppError::StorageUnavailable.into())
            });
        }
        result?;
        closed
    }
    async fn drive(
        &mut self,
        commands: &mut mpsc::Receiver<Queued>,
        controls: &mut mpsc::Receiver<Queued>,
    ) -> Result<()> {
        let mut schedule_tick = tokio::time::interval(Duration::from_secs(1));
        schedule_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            // Expiration never waits for a quiet input channel. Only new automatic
            // admission yields to already buffered user/control commands below.
            if self.store.goal_drivers.lock().expire() {
                self.settle_pending = true;
            }
            if !self.shutting_down {
                let pending_stops = std::mem::take(&mut self.store.control.write().pending_stops);
                for scope in pending_stops {
                    self.track_stop(scope);
                }
                if self.store.input_changes.take_projects() {
                    self.publish(Change::ProjectsChanged, None);
                }
                for project_id in self.store.input_changes.take_changed_projects() {
                    self.settle_pending = true;
                    self.publish(Change::ProjectChanged { project_id }, None);
                }
                self.publish_committed_metadata().await?;
                for (id, history_changed) in self.store.input_changes.take() {
                    self.publish_committed_input(id, history_changed).await?;
                }
                self.dispatch().await?;
                self.register_host_waits().await;
            }
            if self.settle_pending {
                self.settle_pending = false;
                self.settle().await?;
            }
            if !self.dispatch_targets.is_empty() {
                continue;
            }
            if !self.shutting_down
                && commands.is_empty()
                && controls.is_empty()
                && self.store.goal_drivers.lock().take_pending()
            {
                self.drive_goals(commands, controls).await?;
                // The driver can revoke its final grant while awaiting the Store.
                // Settle now, before entering select without any remaining timer.
                self.settle_pending = false;
                self.settle().await?;
            }
            if self.shutting_down
                && self.claims.is_empty()
                && self.tasks.is_empty()
                && self.bot_schedules.is_empty()
            {
                return Ok(());
            }
            let deadline = self
                .next_message_update
                .into_iter()
                .chain(self.agent_waits.iter().map(|wait| wait.deadline))
                .chain(self.host_waits.iter().map(|wait| wait.deadline))
                .chain(self.store.goal_drivers.lock().next_deadline())
                .min();
            let changes = self.store.input_changes.clone();
            tokio::select! {
                _ = changes.ready.notified(), if !self.shutting_down => { self.settle_pending = true; },
                queued = controls.recv(), if !self.shutting_down => match queued {
                    Some(queued) => self.handle(queued.command).await?,
                    None => self.begin_shutdown(None),
                },
                event = self.event_receiver.recv() => {
                    if let Some(event) = event {
                        self.engine_event(event).await?;
                    }
                },
                _ = schedule_tick.tick(), if !self.shutting_down => {
                    self.tick_schedules().await?;
                },
                completed = self.bot_schedules.join(), if !self.bot_schedules.is_empty() => {
                    if let Some(completed) = completed {
                        self.finish_schedule(completed).await?;
                    }
                },
                completed = self.claims.join_next(), if !self.claims.is_empty() => {
                    if let Some(completed) = completed {
                        let (id, claim) = completed.map_err(|error| AshError::Storage(Box::new(error)))?;
                        self.finish_claim(id, claim).await?;
                    }
                },
                completed = self.tasks.join_next_with_id(), if !self.tasks.is_empty() => {
                    if let Some(completed) = completed {
                        self.completed(completed).await?;
                    }
                },
                queued = commands.recv(), if !self.shutting_down => match queued {
                    Some(queued) => self.handle(queued.command).await?,
                    None => self.begin_shutdown(None),
                },
                _ = async {
                    match deadline {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    self.settle_agent_waits().await;
                    if self.next_message_update.is_some_and(|at| at <= Instant::now()) {
                        self.flush_messages();
                    }
                }
            }
        }
    }
    async fn handle(&mut self, command: Command) -> Result<()> {
        self.settle_pending = true;
        self.store.goal_drivers.lock().wake();
        match command {
            Command::PromoteInput {
                branch_id,
                item_id,
                turn_id,
                reply,
            } => {
                let result = self.promote_input(branch_id, item_id, turn_id).await;
                let _ = reply.send(result);
            }
            Command::Compact {
                session_id,
                expected_revision,
                reply,
            } => {
                if let Err((error, reply)) = self
                    .start_compact(session_id, expected_revision, reply)
                    .await
                {
                    let _ = reply.send(Err(error));
                }
            }
            #[cfg(test)]
            Command::TestFence { reply } => {
                let _ = reply.send(Ok(()));
            }
            Command::Shutdown { reply } => self.begin_shutdown(Some(reply)),
            Command::WaitAgent {
                context,
                args,
                reply,
            } => self.wait_agent(context, args, reply).await,
        }
        Ok(())
    }
    async fn refresh_project_navigation(&mut self) -> Result<()> {
        self.publish(Change::ProjectsChanged, None);
        Ok(())
    }

    pub fn is_stopping(&self, session: &Session) -> bool {
        self.store.control.read().is_stopping(session)
    }
    async fn promote_input(
        &mut self,
        branch_id: BranchId,
        item_id: ItemId,
        turn_id: TurnId,
    ) -> Result<()> {
        let active = self
            .active
            .values()
            .find(|active| active.turn.id == turn_id && active.turn.branch_id == branch_id)
            .ok_or(AppError::Conflict)?;
        if active.receiving != Receiving::Open || active.reservations.lock().contains_key(&item_id)
        {
            return Err(AppError::Conflict.into());
        }
        let session = active.session.id;
        self.store
            .validate_promotion(
                session,
                branch_id,
                turn_id,
                item_id,
                active.cancellation.clone(),
            )
            .await?;
        // No other Runtime action can close this turn's inbox or consume the
        // input before we record the promotion. A subsequent withdrawal wins
        // the same way as after any successful promotion.
        self.active
            .get_mut(&session)
            .ok_or(AppError::Conflict)?
            .promoted
            .insert(item_id);
        self.settle_pending = true;
        Ok(())
    }
    #[cfg(feature = "crash-test-fixture")]
    async fn pause_after_claim() {
        if std::env::var("ASH_FAULT_AT").ok().as_deref() != Some("after_claim") {
            return;
        }
        let ready = std::env::var("ASH_FAULT_READY").ok();
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(path) = ready {
                let _ = std::fs::write(path, "after_claim");
            }
            std::thread::park_timeout(std::time::Duration::from_secs(60));
        })
        .await;
    }
    pub(crate) async fn resolve_model(
        &mut self,
        session: Session,
        is_bot: bool,
        expected: Option<u64>,
    ) -> Result<(Session, Arc<Models>)> {
        let (updated, models) = self
            .store
            .resolve_session_model(session.id, is_bot, expected, self.catalog.clone())
            .await?;
        if updated.config.model != session.config.model {
            self.publish_session_record(&updated).await?;
        }
        Ok((updated, models))
    }
    pub(crate) fn at_capacity(&self) -> bool {
        let waiting = self
            .agent_waits
            .iter()
            .map(|wait| wait.context.session_id)
            .collect::<HashSet<_>>()
            .len();
        let total = self.active.len() + self.claiming.len();
        total >= 64 || total.saturating_sub(waiting) >= 32
    }
    async fn dispatch(&mut self) -> Result<()> {
        let mut targets = std::mem::take(&mut self.dispatch_targets);
        let scan = std::mem::take(&mut self.scan_dispatch)
            || (self.dispatch_at_capacity && !self.at_capacity());
        let candidates = if scan {
            self.dispatch_at_capacity = false;
            let mut candidates = self.store.dispatch_candidates().await?;
            targets.retain(|id| !candidates.contains(id));
            candidates.extend(targets);
            candidates
        } else {
            targets.into_iter().collect()
        };
        for id in candidates {
            if self.active.contains_key(&id) {
                continue;
            }
            if self.claiming.contains(&id) {
                self.claim_dirty.insert(id);
                continue;
            }
            if self.at_capacity() {
                self.dispatch_at_capacity = true;
                break;
            }
            self.claiming.insert(id);
            let store = self.store.clone();
            let catalog = self.catalog.clone();
            self.claims.spawn(async move {
                let result = Self::claim_session(&store, catalog, id).await;
                (id, result)
            });
        }
        Ok(())
    }

    async fn claim_session(
        store: &Store,
        catalog: SharedCatalog,
        id: SessionId,
    ) -> Result<Option<storage::DispatchClaim>> {
        let result = store.claim_session(id, catalog).await?;
        #[cfg(feature = "crash-test-fixture")]
        if result.is_some() {
            Self::pause_after_claim().await;
        }
        Ok(result)
    }

    async fn finish_claim(
        &mut self,
        id: SessionId,
        claim: Result<Option<storage::DispatchClaim>>,
    ) -> Result<()> {
        self.claiming.remove(&id);
        let dirty = self.claim_dirty.remove(&id);
        self.settle_pending = true;
        let claim = match claim {
            Ok(claim) => claim,
            Err(AshError::App(AppError::NotFound)) => return Ok(()),
            Err(error) => return Err(error),
        };
        let Some(claim) = claim else {
            if dirty {
                self.wake_dispatch(id);
            }
            return Ok(());
        };
        let storage::DispatchClaim {
            session,
            input,
            turn,
            workspace,
            is_bot,
            models,
        } = claim;
        let environment = ExecutionEnvironment {
            workspace,
            role: if is_bot {
                ExecutionRole::Bot
            } else {
                ExecutionRole::Ordinary
            },
        };
        tracing::debug!(target: "ash_app::execution", phase = "admitted", session_id = %id, branch_id = %turn.branch_id, turn_id = %turn.id, item_id = %input.id);
        if self.shutting_down || self.is_stopping(&session) {
            self.store.execution_cancellation(turn.id).cancel();
        }
        self.start(
            &session,
            &turn,
            vec![input.as_ref().clone()],
            environment,
            models,
            None,
        );
        self.publish_history_changed(&session);
        self.publish(Change::QueueChanged { session_id: id }, Some(&session));
        self.publish(Change::BranchesChanged { session_id: id }, Some(&session));
        self.publish_session_record(&session).await?;
        Ok(())
    }
    pub(crate) fn start(
        &mut self,
        session: &Session,
        turn: &Turn,
        confirmed: Vec<Item>,
        environment: ExecutionEnvironment,
        models: Arc<Models>,
        compact_reply: Option<Reply<()>>,
    ) {
        let TurnState::Running {
            execution,
            usage: durable_usage,
            ..
        } = turn.state
        else {
            return;
        };
        let (kind, current) = match execution {
            TurnKind::Conversation => (ash_core::MessageKind::Normal, Some(turn.id)),
            TurnKind::Compaction => (ash_core::MessageKind::Compaction, None),
        };
        let branch_id = turn.branch_id;
        let history = ExecutionHistory { branch_id, current };
        let session_id = turn.session_id;
        let turn_id = turn.id;
        let resources = self.resources.clone();
        let catalog = self.catalog.clone();
        let store = self.store.clone();
        let events = self.events.clone();
        let limits = self.limits.clone();
        let cancellation = self.store.execution_cancellation(turn_id);
        let cancel = cancellation.clone();
        let saved = session.clone();
        let handle = self.tasks.spawn(async move {
            let committer = Committer::new(turn_id, events.clone());
            let setup =
                resources.prepare_execution(&store, saved, environment, &models, history, &catalog);
            let setup = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(AshError::Cancelled),
                result = setup => result,
            };
            match setup {
                Ok(PreparedExecution {
                    route,
                    client,
                    agent,
                    context,
                }) if !cancel.is_cancelled() => {
                    engine::run(
                        client,
                        agent,
                        context,
                        engine::Execution {
                            session_id,
                            kind,
                            committer,
                            events: Events::new(turn_id, route, events)
                                .with_inbox()
                                .with_historical_quotes(move |cursor, bytes| {
                                    let store = store.clone();
                                    async move {
                                        let path = store.context(branch_id, current).await?;
                                        crate::compaction_history::quotes(&path, cursor, bytes)
                                    }
                                }),
                            cancellation: cancel,
                            limits,
                        },
                    )
                    .await
                }
                Ok(_) | Err(AshError::Cancelled) => {
                    committer.finish(TurnResult::Cancelled, durable_usage)
                }
                Err(error) => {
                    committer.finish(TurnResult::Failed(error.to_string()), durable_usage)
                }
            }
        });
        let mut temporary_parts = crate::active_parts::ActiveParts::default();
        temporary_parts.start_position = confirmed.last().map_or(0, |item| item.position + 1);
        temporary_parts.usage = durable_usage;
        let confirmed_output = confirmed.iter().any(item_has_output);
        let temporary_parts = Arc::new(parking_lot::Mutex::new(temporary_parts));
        self.store
            .active_parts
            .write()
            .insert(session.id, (turn.id, temporary_parts.clone()));
        self.active.insert(
            session.id,
            ActiveExecution {
                published_usage: durable_usage,
                confirmed_output,
                published_output: confirmed_output,
                update_pending: false,
                turn: turn.clone(),
                confirmed,
                temporary_parts,
                session: session.clone(),
                cancellation,
                task_id: handle.id(),
                compact_reply,
                reservations: Default::default(),
                promoted: HashSet::new(),
                receipt_ids: HashSet::new(),
                receiving: Receiving::Open,
                staged: None,
            },
        );
    }
    fn close_inbox(&mut self, turn_id: TurnId) -> Result<()> {
        let active = self
            .active
            .values_mut()
            .find(|active| active.turn.id == turn_id)
            .ok_or(AppError::Conflict)?;
        active.receiving = Receiving::Closing;
        Ok(())
    }
    async fn receive_inputs(&mut self, turn_id: TurnId) -> Result<Option<engine::InputBatch>> {
        let active = self
            .active
            .values()
            .find(|a| a.turn.id == turn_id)
            .ok_or(AppError::Conflict)?;
        if active.receiving != Receiving::Open
            || active.cancellation.is_cancelled()
            || self.is_stopping(&active.session)
            || !active.reservations.lock().is_empty()
        {
            return Err(AppError::Conflict.into());
        }
        let session_id = active.session.id;
        let branch_id = active.turn.branch_id;
        let promoted = active.promoted.clone();
        let (part_id, items) = self
            .store
            .reserve_inbox(
                session_id,
                branch_id,
                turn_id,
                promoted.clone(),
                active.reservations.clone(),
                active.cancellation.clone(),
            )
            .await?;
        let mut ordered = Vec::with_capacity(items.len());
        for item in items {
            let ash_core::ItemBody::Message {
                source,
                content,
                submission: Some(submission),
                ..
            } = &item.body
            else {
                return Err(AppError::Conflict.into());
            };
            if submission.original_mode == ash_core::InputMode::Followup
                && !promoted.contains(&item.id)
            {
                continue;
            }
            let input = crate::turn_parts::input(item.id, source, content)?;
            ordered.push((submission.queue_order, item, input));
        }
        ordered.sort_by_key(|(order, _, _)| *order);
        let active = self.active.get_mut(&session_id).ok_or(AppError::Conflict)?;
        active
            .promoted
            .retain(|id| ordered.iter().any(|(_, item, _)| item.id == *id));
        if ordered.is_empty() {
            return Ok(None);
        }
        let mut inputs = Vec::with_capacity(ordered.len());
        for (_, item, input) in ordered {
            inputs.push(engine::InboxInput {
                id: item.id,
                content: Arc::new(input),
            });
        }
        Ok(Some(engine::InputBatch { part_id, inputs }))
    }
    pub(crate) async fn collaboration_input_available(
        &self,
        session_id: SessionId,
    ) -> Result<bool> {
        let active = self.active.get(&session_id).ok_or(AppError::Conflict)?;
        if active.receiving != Receiving::Open
            || active.cancellation.is_cancelled()
            || self.is_stopping(&active.session)
        {
            return Ok(false);
        }
        let reserved = active.reservations.lock().keys().copied().collect();
        self.store
            .input_available(
                active.turn.branch_id,
                active.turn.id,
                active.promoted.clone(),
                reserved,
            )
            .await
    }
    async fn accept_initial(&mut self, turn_id: TurnId) -> Result<()> {
        let active = self
            .active
            .values()
            .find(|active| active.turn.id == turn_id)
            .ok_or(AppError::Conflict)?;
        if active.cancellation.is_cancelled() || self.is_stopping(&active.session) {
            return Err(AshError::Cancelled);
        }
        let ash_core::TurnState::Running { usage, .. } = &active.turn.state else {
            return Err(AppError::Conflict.into());
        };
        let session_id = active.session.id;
        let expected_next_position = active.confirmed.last().map_or(0, |item| item.position + 1);
        let batch = storage::transactions::Confirmation {
            expected_next_position,
            items: Vec::new(),
            consume: Vec::new(),
            accept_initial: true,
            usage: *usage,
        };
        let (turn, confirmed) = self.store.confirm(turn_id, batch, HashSet::new()).await?;
        let active = self.active.get_mut(&session_id).ok_or(AppError::Conflict)?;
        active.turn = turn;
        active.confirmed = confirmed;
        tracing::debug!(target: "ash_app::execution", phase = "input_accepted", %session_id, %turn_id);
        Ok(())
    }
    async fn engine_event(&mut self, event: EngineEvent) -> Result<()> {
        let turn_id = match &event {
            EngineEvent::Commit(request) => request.turn_id,
            EngineEvent::AcceptInput { turn_id, .. }
            | EngineEvent::Inbox { turn_id, .. }
            | EngineEvent::CloseInbox { turn_id, .. }
            | EngineEvent::Stage { turn_id, .. }
            | EngineEvent::Inspect { turn_id, .. }
            | EngineEvent::Change { turn_id, .. }
            | EngineEvent::Tool { turn_id, .. } => *turn_id,
        };
        let observed = self
            .active
            .values()
            .find(|active| active.turn.id == turn_id)
            .is_some_and(|active| {
                self.store
                    .observers
                    .lock()
                    .watchers
                    .values()
                    .any(|watcher| watcher.observes_session_events(&active.session))
            });
        let changed_session = match event {
            EngineEvent::AcceptInput { turn_id, reply } => {
                let result = self.accept_initial(turn_id).await;
                let _ = reply.send(result);
                return Ok(());
            }
            EngineEvent::Inbox { turn_id, reply } => {
                let result = self.receive_inputs(turn_id).await;
                let _ = reply.send(result);
                return Ok(());
            }
            EngineEvent::CloseInbox { turn_id, reply } => {
                let _ = reply.send(self.close_inbox(turn_id));
                return Ok(());
            }
            EngineEvent::Commit(request) => return self.commit(request).await,
            EngineEvent::Stage { turn_id, parts } => {
                let Some(active) = self
                    .active
                    .values_mut()
                    .find(|active| active.turn.id == turn_id)
                else {
                    return Ok(());
                };
                if parts.iter().any(|part| {
                    active
                        .confirmed
                        .iter()
                        .any(|confirmed| confirmed.id == ItemId::from(uuid::Uuid::from(part.id)))
                }) {
                    return Err(AppError::Conflict.into());
                }
                active.temporary_parts.lock().stage(&parts, observed)?;
                active.staged = Some(parts);
                active.update_pending = true;
                None
            }
            EngineEvent::Inspect { turn_id, reply } => {
                let result = self
                    .active
                    .values()
                    .find(|active| active.turn.id == turn_id)
                    .map(|active| active.temporary_parts.lock().parts.clone())
                    .ok_or_else(|| AppError::NotFound.into());
                let _ = reply.send(result);
                return Ok(());
            }
            EngineEvent::Change {
                turn_id,
                changes,
                usage,
            } => {
                let Some(active) = self.active.values_mut().find(|a| a.turn.id == turn_id) else {
                    return Ok(());
                };
                let old = active.current_step();
                for change in changes {
                    active.temporary_parts.lock().apply(change, observed)?;
                }
                active.temporary_parts.lock().usage = usage;
                let current = active.current_step();
                let changed = activity_changed(old.as_ref(), current.as_ref());
                active.update_pending = true;
                changed.then_some(active.session.id)
            }
            EngineEvent::Tool { turn_id, part } => {
                let Some(active) = self.active.values_mut().find(|a| a.turn.id == turn_id) else {
                    return Ok(());
                };
                let old = active.current_step();
                active.temporary_parts.lock().put(*part, observed)?;
                let current = active.current_step();
                let changed = activity_changed(old.as_ref(), current.as_ref());
                active.update_pending = true;
                changed.then_some(active.session.id)
            }
        };
        if self
            .active
            .values()
            .any(|active| active.temporary_parts.lock().pending_bytes >= 64 * 1024)
        {
            self.flush_messages();
        } else {
            self.schedule_update();
        }
        if let Some(id) = changed_session {
            self.publish_session(id).await?;
        }
        Ok(())
    }
    async fn commit(&mut self, request: CommitRequest) -> Result<()> {
        self.settle_pending = true;
        let turn_id = request.turn_id;
        let Some(session) = self
            .active
            .values()
            .find(|active| active.turn.id == turn_id)
            .map(|active| active.session.clone())
        else {
            let _ = request.reply.send(Err(AppError::Conflict.into()));
            return Ok(());
        };
        let active = self.active.get_mut(&session.id).ok_or(AppError::Conflict)?;
        let Some(parts) = active.staged.take() else {
            let _ = request.reply.send(Err(AppError::Conflict.into()));
            return Ok(());
        };
        let part_ids: HashSet<_> = request.part_ids.iter().copied().collect();
        if part_ids.len() != request.part_ids.len()
            || !parts
                .iter()
                .map(|part| part.id)
                .eq(request.part_ids.iter().copied())
            || !request.usage.covers(active.live_usage())
        {
            let _ = request.reply.send(Err(AppError::Conflict.into()));
            return Ok(());
        }
        let (batch, promoted, receipt_ids) = match confirmation_batch(
            &active.turn,
            &active.confirmed,
            &parts,
            request.usage,
            &active.reservations.lock(),
            &active.promoted,
            &active.receipt_ids,
        ) {
            Ok(batch) => batch,
            Err(error) => {
                let _ = request.reply.send(Err(error));
                return Ok(());
            }
        };
        let consumed = batch.consume.clone();
        let changed: HashSet<_> = consumed
            .iter()
            .copied()
            .chain(batch.items.iter().map(|item| item.id))
            .collect();
        self.flush_messages();
        let timeline_before = self
            .active
            .get(&session.id)
            .map(|active| {
                active
                    .temporary_parts
                    .lock()
                    .timeline_facts(turn_id)
                    .into_iter()
                    .filter(|fact| changed.contains(&fact.cursor.item_id))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        match self.store.confirm(turn_id, batch, promoted).await {
            Ok((turn, confirmed)) => {
                tracing::debug!(target: "ash_app::execution", phase = "confirmed", session_id = %session.id, %turn_id, items = changed.len(), consumed = consumed.len());
                for item_id in &changed {
                    tracing::debug!(target: "ash_app::execution", phase = "item_confirmed", session_id = %session.id, %turn_id, %item_id);
                }
                let detail_ids = confirmed
                    .iter()
                    .filter(|item| changed.contains(&item.id))
                    .map(|item| item.id)
                    .collect::<Vec<_>>();
                let timeline_after = confirmed
                    .iter()
                    .filter(|item| changed.contains(&item.id))
                    .filter_map(crate::storage::timeline::from_item)
                    .collect::<Vec<_>>();
                let timeline_changed = timeline_before != timeline_after;
                if let Some(active) = self.active.get_mut(&session.id) {
                    for id in &consumed {
                        active.reservations.lock().remove(id);
                        active.promoted.remove(id);
                    }
                    active.turn = turn.clone();
                    active.receipt_ids = receipt_ids;
                    // Confirmation appends immutable Items; temporary parts never enter this tally.
                    for item in confirmed.iter().skip(active.confirmed.len()) {
                        active.confirmed_output |= item_has_output(item);
                    }
                    active.confirmed = confirmed;
                    {
                        let mut parts = active.temporary_parts.lock();
                        parts.discard_confirmed();
                        parts.start_position =
                            active.confirmed.last().map_or(0, |item| item.position + 1);
                    }
                    if active.published_output != active.confirmed_output {
                        active.published_output = active.confirmed_output;
                    }
                    active.temporary_parts.lock().usage = request.usage;
                }
                if !consumed.is_empty() {
                    self.publish_history_changed(&session);
                }
                if timeline_changed {
                    self.publish(
                        Change::TimelineChanged {
                            session_id: session.id,
                            turn_id,
                        },
                        Some(&session),
                    );
                }
                if !detail_ids.is_empty() {
                    self.publish(
                        Change::ItemsChanged {
                            session_id: session.id,
                            turn_id,
                            item_ids: detail_ids,
                        },
                        Some(&session),
                    );
                }
                self.publish(
                    Change::TurnChanged {
                        session_id: session.id,
                        turn_id,
                    },
                    Some(&session),
                );
                if !consumed.is_empty() {
                    self.publish(
                        Change::QueueChanged {
                            session_id: session.id,
                        },
                        Some(&session),
                    );
                }
                let _ = request.reply.send(Ok(parts));
                self.publish_session(session.id).await?;
            }
            Err(error) => {
                // No successful confirmation was acknowledged; diagnostics cannot
                // establish whether an external or storage effect took place.
                tracing::warn!(target: "ash_app::execution", phase = "confirmation_failed", session_id = %session.id, %turn_id, acknowledged = false);
                let _ = request.reply.send(Err(error));
            }
        }
        Ok(())
    }
    async fn completed(
        &mut self,
        result: std::result::Result<
            (tokio::task::Id, engine::ExecutionOutcome),
            tokio::task::JoinError,
        >,
    ) -> Result<()> {
        self.settle_pending = true;
        self.store.goal_drivers.lock().wake();
        let (task_id, outcome) = match result {
            Ok(completed) => completed,
            Err(error) => {
                let active = self
                    .active
                    .values()
                    .find(|a| a.task_id == error.id())
                    .ok_or(AppError::Conflict)?;
                (
                    error.id(),
                    engine::ExecutionOutcome {
                        turn_id: active.turn.id,
                        result: TurnResult::Failed(format!("execution task failed: {error}")),
                        usage: active.live_usage(),
                    },
                )
            }
        };
        let queued = self.event_receiver.len();
        for _ in 0..queued {
            if let Ok(event) = self.event_receiver.try_recv() {
                self.engine_event(event).await?;
            }
        }
        self.flush_messages();
        let turn_id = outcome.turn_id;
        let id = self
            .active
            .iter()
            .find(|(_, a)| a.task_id == task_id && a.turn.id == turn_id)
            .map(|(id, _)| *id)
            .ok_or(AppError::Conflict)?;
        let live = self.active[&id].live_usage();
        let usage = Usage {
            input_tokens: outcome.usage.input_tokens.max(live.input_tokens),
            output_tokens: outcome.usage.output_tokens.max(live.output_tokens),
            generation_ms: outcome.usage.generation_ms.max(live.generation_ms),
        };
        let result = outcome.result;
        let (turn, notification) = self
            .store
            .finish_execution(turn_id, result.clone(), usage)
            .await?;
        let outcome = match &result {
            ash_core::TurnResult::Yielded => "yielded",
            ash_core::TurnResult::Stopped(_) => "stopped",
            ash_core::TurnResult::Cancelled => "cancelled",
            ash_core::TurnResult::Interrupted => "interrupted",
            ash_core::TurnResult::Truncated => "truncated",
            ash_core::TurnResult::Failed(_) => "failed",
        };
        tracing::debug!(target: "ash_app::execution", phase = "finished", session_id = %id, %turn_id, outcome);
        self.store.active_parts.write().remove(&id);
        self.store.reservations.lock().remove(&id);
        let active = self.active.remove(&id).ok_or(AppError::Conflict)?;
        let changes = {
            let mut parts = active.temporary_parts.lock();
            parts.clear(true);
            parts.take_changes()
        };
        for change in changes {
            if let crate::active_parts::ActiveChange::Remove(item_ids) = change {
                self.publish(
                    Change::ItemsRemoved {
                        session_id: id,
                        turn_id,
                        item_ids,
                    },
                    Some(&active.session),
                );
            }
        }
        self.publish_history_changed(&active.session);
        self.publish(
            Change::TimelineChanged {
                session_id: id,
                turn_id,
            },
            Some(&active.session),
        );
        self.publish(
            Change::TurnChanged {
                session_id: id,
                turn_id,
            },
            Some(&active.session),
        );
        self.publish(
            Change::QueueChanged { session_id: id },
            Some(&active.session),
        );
        // The terminal facts are already committed. Invalidate before Goal or directory work.
        self.goal_round_finished(&turn).await?;
        self.publish_session(id).await?;
        if let Some(input) = notification {
            let parent = self.store.session(input.session_id).await?;
            self.publish_agent_input(&parent, input, true).await?;
        }
        if let Some(reply) = active.compact_reply {
            let result = match result {
                ash_core::TurnResult::Failed(error) => Err(AshError::Config(error.into())),
                ash_core::TurnResult::Cancelled => Err(AshError::Cancelled),
                _ => Ok(()),
            };
            let _ = reply.send(result);
        }
        self.store.retire_execution(turn_id);
        self.wake_dispatch(id);
        Ok(())
    }
    fn schedule_update(&mut self) {
        if self.next_message_update.is_none()
            && self.active.values().any(|active| active.update_pending)
        {
            self.next_message_update = Some(Instant::now() + Duration::from_millis(50));
        }
    }
    fn flush_messages(&mut self) {
        self.next_message_update = None;
        let mut publications = Vec::new();
        for active in self.active.values_mut() {
            if !std::mem::take(&mut active.update_pending) {
                continue;
            }
            let turn_id = active.turn.id;
            let session = active.session.clone();
            if active.temporary_parts.lock().timeline_changed(turn_id) {
                publications.push((
                    Change::TimelineChanged {
                        session_id: session.id,
                        turn_id,
                    },
                    session.clone(),
                ));
            }
            let changes = active.temporary_parts.lock().take_changes();
            let mut detail_ids = Vec::new();
            for change in changes {
                match change {
                    crate::active_parts::ActiveChange::Upsert(item_id) => detail_ids.push(item_id),
                    crate::active_parts::ActiveChange::Remove(item_ids) => {
                        if !detail_ids.is_empty() {
                            publications.push((
                                Change::ItemsChanged {
                                    session_id: session.id,
                                    turn_id,
                                    item_ids: std::mem::take(&mut detail_ids),
                                },
                                session.clone(),
                            ));
                        }
                        publications.push((
                            Change::ItemsRemoved {
                                session_id: session.id,
                                turn_id,
                                item_ids,
                            },
                            session.clone(),
                        ));
                    }
                }
            }
            if !detail_ids.is_empty() {
                publications.push((
                    Change::ItemsChanged {
                        session_id: session.id,
                        turn_id,
                        item_ids: detail_ids,
                    },
                    session.clone(),
                ));
            }
            let output = active.confirmed_output || active.temporary_parts.lock().has_output();
            let changed_output = (active.published_output != output).then_some(output);
            let live_usage = active.live_usage();
            let usage_changed = active.published_usage != live_usage;
            if changed_output.is_some() || usage_changed {
                active.published_usage = live_usage;
                active.published_output = output;
                publications.push((
                    Change::TurnChanged {
                        session_id: session.id,
                        turn_id,
                    },
                    session,
                ));
            }
        }
        for (change, session) in publications {
            self.publish(change, Some(&session));
        }
    }
    pub fn publish(&mut self, change: Change, session: Option<&Session>) {
        self.store.observers.lock().publish(change, session);
    }
    async fn publish_committed_metadata(&mut self) -> Result<()> {
        for (project_id, roots) in self.store.input_changes.take_archived() {
            self.settle_pending = true;
            self.publish_archived_sessions(project_id, roots);
        }
        for (id, copied) in self.store.input_changes.take_changed_sessions() {
            self.settle_pending = true;
            match self.store.session(id).await {
                Ok(session) if copied => self.publish_copy(&session).await,
                Ok(session) => self.publish_session_record(&session).await?,
                Err(AshError::App(AppError::NotFound)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    async fn publish_copy(&mut self, session: &Session) {
        let navigation = async {
            if self.store.internal_workspace(session.project_id).await? {
                self.refresh_project_navigation().await?;
            }
            Ok::<_, AshError>(())
        }
        .await;
        if let Err(error) = navigation {
            tracing::error!(%error, session_id = %session.id, "cannot publish copied session's project directory");
            self.store.observers.lock().watchers.retain(|_, watcher| {
                if watcher.scopes.keys().any(|scope| *scope == Scope::Projects) {
                    watcher.close(AppError::StorageUnavailable);
                    false
                } else {
                    true
                }
            });
        }
        if let Err(error) = self.publish_session_record(session).await {
            tracing::error!(%error, session_id = %session.id, "cannot publish copied session");
            self.store.observers.lock().watchers.retain(|_, watcher| {
                if watcher.observes_session(session) {
                    watcher.close(AppError::StorageUnavailable);
                    false
                } else {
                    true
                }
            });
        }
    }
    pub async fn publish_session(&mut self, id: SessionId) -> Result<()> {
        let session = self.store.session(id).await?;
        self.publish_session_record(&session).await
    }
    async fn publish_session_record(&mut self, session: &Session) -> Result<()> {
        if !self
            .store
            .observers
            .lock()
            .watchers
            .values()
            .any(|watcher| watcher.observes_session(session))
        {
            return Ok(());
        }
        self.publish(
            Change::SessionChanged {
                session_id: session.id,
            },
            Some(session),
        );
        Ok(())
    }
    pub(crate) fn wake_dispatch(&mut self, session: SessionId) {
        if !self.shutting_down {
            self.dispatch_targets.insert(session);
        }
    }

    async fn publish_committed_input(
        &mut self,
        id: SessionId,
        history_changed: bool,
    ) -> Result<()> {
        let session = match self.store.session(id).await {
            Ok(session) => session,
            Err(AshError::App(AppError::NotFound)) => return Ok(()),
            Err(error) => return Err(error),
        };
        self.wake_dispatch(id);
        self.settle_pending = true;
        self.publish(Change::QueueChanged { session_id: id }, Some(&session));
        if history_changed {
            self.publish_history_changed(&session);
        }
        if let Err(error) = self.publish_session_record(&session).await {
            tracing::error!(%error, session_id = %id, "cannot publish accepted input");
            self.store.observers.lock().watchers.retain(|_, watcher| {
                if watcher.observes_session(&session) {
                    watcher.close(AppError::StorageUnavailable);
                    false
                } else {
                    true
                }
            });
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn stop_scope(&mut self, id: SessionId) -> Result<()> {
        let installed = self.store.control.write().scopes.insert(id);
        if let Err(error) = self.store.pause_dispatch_scope(id).await {
            if installed {
                self.store.control.write().scopes.remove(&id);
            }
            return Err(error);
        }
        self.track_stop(id);
        Ok(())
    }

    fn track_stop(&mut self, id: SessionId) {
        self.store
            .goal_drivers
            .lock()
            .disarm(id, crate::GoalDisarmReason::Stop);
        self.bot_schedules.cancel_bot(id);
        #[cfg(target_os = "linux")]
        self.store.agent_terminals.cancel_scope(id);
        self.stopping.entry(id).or_default();
        let affected = self
            .active
            .values()
            .filter(|v| v.session.id == id || v.session.root_id == id)
            .map(|v| v.session.id)
            .collect::<Vec<_>>();
        for target in affected {
            if let Some(active) = self.active.get(&target) {
                active.cancellation.cancel();
            }
        }
        // Remove pending targets in settle(), using the durable scope relationship.
        self.settle_pending = true;
    }
    async fn start_compact(
        &mut self,
        session_id: SessionId,
        revision: u64,
        reply: Reply<()>,
    ) -> std::result::Result<(), (AshError, Reply<()>)> {
        let result = if self.at_capacity()
            || self.active.contains_key(&session_id)
            || self.claiming.contains(&session_id)
        {
            Err(AppError::Busy.into())
        } else {
            self.store
                .claim_compaction(session_id, revision, self.catalog.clone())
                .await
        };
        match result {
            Ok(storage::CompactionClaim {
                session,
                turn,
                environment,
                models,
            }) => {
                self.start(
                    &session,
                    &turn,
                    Vec::new(),
                    environment,
                    models,
                    Some(reply),
                );
                self.publish_history_changed(&session);
                self.publish(
                    Change::BranchesChanged {
                        session_id: session.id,
                    },
                    Some(&session),
                );
                if self.publish_session(session_id).await.is_err() {
                    tracing::error!(%session_id, turn_id = %turn.id, "cannot publish compaction state");
                }
                Ok(())
            }
            Err(error) => Err((error, reply)),
        }
    }
    fn publish_archived_sessions(&mut self, project_id: ProjectId, roots: HashSet<SessionId>) {
        let change = Arc::new(Change::SessionsChanged { project_id });
        self.store.observers.lock().watchers.retain(|_, watcher| {
            let scopes = watcher
                .scopes
                .iter()
                .filter_map(|(scope, root)| match scope {
                    Scope::Project { project_id: id } if *id == project_id => Some(scope.clone()),
                    Scope::Session { session_id }
                        if roots.contains(&root.unwrap_or(*session_id)) =>
                    {
                        Some(scope.clone())
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            scopes.is_empty()
                || watcher
                    .send(Observed::Change {
                        scopes,
                        change: change.clone(),
                        budget: None,
                    })
                    .is_ok()
        });
    }
    async fn settle(&mut self) -> Result<()> {
        let barriers = self.stopping.keys().copied().collect::<Vec<_>>();
        for scope in barriers {
            let affected = self.store.sessions(None, Some(scope)).await?;
            let mut ids = affected.into_iter().map(|s| s.id).collect::<Vec<_>>();
            if !ids.contains(&scope) {
                ids.push(scope);
            }
            self.store.pause_dispatch_scope(scope).await?;
            if !ids
                .iter()
                .any(|id| self.active.contains_key(id) || self.claiming.contains(id))
                && !ids
                    .iter()
                    .any(|id| self.store.control.read().branches.contains(id))
            {
                #[cfg(target_os = "linux")]
                if !crate::agent_terminal::wait_cleanup(self.store.agent_terminals.cancel_scope(scope)).await {
                    tracing::warn!(%scope, "private terminal cleanup is still in progress while settling Stop");
                }
                let settled = |runtime: &Self| {
                    let mut flags = runtime.store.control.write();
                    flags.scopes.remove(&scope);
                    flags.pending_stops.remove(&scope);
                    flags.stop_settled.remove(&scope)
                };
                let completion;
                let deleting = self.store.pending_deletions.lock().contains_key(&scope);
                if deleting {
                    let result = self.store.delete_session(scope).await;
                    let reply = self
                        .store
                        .pending_deletions
                        .lock()
                        .remove(&scope)
                        .ok_or(AppError::Conflict)?
                        .reply;
                    completion = settled(self);
                    match result {
                        Ok(deleted) => {
                            let mut internal_owner = false;
                            for session in deleted {
                                self.store.goal_drivers.lock().forget(session.id);
                                internal_owner |=
                                    self.store.internal_workspace(session.project_id).await?;
                            }
                            if internal_owner {
                                self.refresh_project_navigation().await?;
                            }
                            let _ = reply.send(Ok(()));
                        }
                        Err(error) => {
                            let _ = reply.send(Err(error));
                        }
                    }
                } else {
                    completion = settled(self);
                    for id in ids {
                        self.publish_session(id).await?;
                    }
                }
                if let Some(completion) = completion {
                    completion.settled.cancel();
                }
                if let Some(replies) = self.stopping.remove(&scope) {
                    for reply in replies {
                        let _ = reply.send(Ok(()));
                    }
                }
            }
        }
        self.settle_agent_waits().await;
        self.settle_drains().await;
        Ok(())
    }
    async fn settle_drains(&self) {
        for (root, mut replies) in self.store.drain_waits.take() {
            replies.retain(|reply| !reply.is_closed());
            if replies.is_empty() {
                continue;
            }
            let busy = self.active.values().any(|v| v.session.root_id == root);
            let pending = if busy {
                Ok(true)
            } else {
                self.store.drain_pending(root).await
            };
            match pending {
                Ok(true) => self.store.drain_waits.restore(root, replies),
                Ok(false) => {
                    for reply in replies {
                        let _ = reply.send(Ok(()));
                    }
                }
                Err(error) => {
                    let error = match error {
                        AshError::App(error) => error,
                        error => {
                            tracing::error!(%root, %error, "cannot settle drain");
                            AppError::StorageUnavailable
                        }
                    };
                    for reply in replies {
                        let _ = reply.send(Err(error.into()));
                    }
                }
            }
        }
    }
    fn begin_shutdown(&mut self, reply: Option<Reply<()>>) {
        self.shutting_down = true;
        self.store.observers.lock().stop_admission();
        self.store.control.write().shutdown = true;
        #[cfg(target_os = "linux")]
        self.store.agent_terminals.cancel_all();
        self.store.shutdown.cancel();
        drop(self.store.drain_waits.take());
        self.store.pending_host_waits.lock().clear();
        self.store.pending_deletions.lock().clear();
        if reply.is_some() {
            self.shutdown_reply = reply;
        }
        self.dispatch_targets.clear();
        self.claim_dirty.clear();
        self.store.goal_drivers.lock().clear();
        self.bot_schedules.cancel_all();
        for active in self.active.values() {
            active.cancellation.cancel();
        }
        for wait in self.host_waits.drain(..) {
            let _ = wait.reply.send(Err(AshError::Cancelled));
        }
        for wait in self.agent_waits.drain(..) {
            let _ = wait.reply.send(Err(AshError::Cancelled));
        }
    }
}

#[cfg(test)]
#[path = "runtime_goal_tests.rs"]
mod goal_tests;

#[cfg(test)]
#[path = "runtime_publication_tests.rs"]
mod publication_tests;

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod step_tests;
