#[path = "dispatch.rs"]
pub(crate) mod dispatch;
use crate::{
    background::{BackgroundCompletion, BackgroundTasks, BackgroundWork},
    harness::Resources,
    models::SharedCatalog,
    session_publication::BranchScope,
    storage::{self, Result, Store},
    Session,
};
use ash_agent::engine;
use ash_core::{AppError, AshError, ItemId, SessionId};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use tokio::{
    sync::{mpsc, oneshot, OwnedSemaphorePermit, Semaphore},
    task::JoinSet,
};
pub(crate) type Reply<T> = oneshot::Sender<Result<T>>;
pub(crate) struct Queued {
    pub command: Command,
    pub _bytes: Option<OwnedSemaphorePermit>,
}
pub(crate) enum Command {
    StartBackground {
        scope: BranchScope,
        title: String,
        work: BackgroundWork,
        origin: Option<(crate::session_publication::ExecutionId, ItemId)>,
        reply: Reply<uuid::Uuid>,
    },
    Compact {
        session_id: SessionId,
        expected_revision: u64,
        reply: Reply<()>,
    },

    Shutdown {
        reply: Reply<()>,
    },
}
pub(crate) struct Runtime {
    pub store: Store,
    pub resources: Arc<Resources>,
    pub catalog: SharedCatalog,
    pub(crate) model: dispatch::RuntimeModel,
    active: HashMap<SessionId, dispatch::ActiveExecution>,
    pub(crate) bot_schedules: crate::schedules::ScheduleRuns,
    background: BackgroundTasks,
    stopping: HashSet<SessionId>,
    tasks: JoinSet<dispatch::TaskOutcome>,
    limits: engine::Limits,
    shutting_down: bool,
    shutdown_reply: Option<Reply<()>>,
    settle_pending: bool,
}
impl Runtime {
    pub fn new(
        store: Store,
        resources: Arc<Resources>,
        catalog: SharedCatalog,
        model: dispatch::RuntimeModel,
    ) -> Self {
        Self {
            store,
            resources,
            catalog,
            model,
            active: HashMap::new(),
            bot_schedules: Default::default(),
            background: Default::default(),
            stopping: Default::default(),
            tasks: JoinSet::new(),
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
        let result = self.drive(&mut commands, &mut controls).await;
        self.begin_shutdown(None);
        drop(commands);
        drop(controls);
        while self.tasks.join_next().await.is_some() {}
        while let Some(completed) = self.bot_schedules.join().await {
            if let Err(error) = self.finish_schedule(completed).await {
                tracing::warn!(%error, "cannot settle a scheduled script during shutdown");
            }
        }
        loop {
            let completed = match self.background.join().await {
                Ok(Some(completed)) => completed,
                Ok(None) => break,
                Err(error) => {
                    tracing::error!(%error, "background worker join failed during shutdown");
                    break;
                }
            };
            if let Err(error) = self.finish_background(completed).await {
                tracing::warn!(%error, "cannot settle a background task during shutdown");
            }
        }

        #[cfg(target_os = "linux")]
        if !crate::agent_terminal::wait_cleanup(self.store.agent_terminals.cancel_all()).await {
            tracing::warn!("private terminal cleanup is still in progress during shutdown");
        }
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
        let mut next_schedule = Some(tokio::time::Instant::now());
        let mut dispatch = true;
        loop {
            if !self.shutting_down {
                self.track_pending_stops();
                if dispatch && !self.at_capacity() {
                    self.dispatch().await?;
                    dispatch = false;
                }
            }
            if self.settle_pending {
                self.settle_pending = false;
                self.settle().await?;
            }
            if self.shutting_down
                && self.tasks.is_empty()
                && self.bot_schedules.is_empty()
                && self.background.is_empty()
            {
                return Ok(());
            }
            let changes = self.store.input_changes.clone();
            tokio::select! {
                _ = changes.ready.notified(), if !self.shutting_down => { self.settle_pending = true; dispatch=true; },
                queued = controls.recv(), if !self.shutting_down => match queued {
                    Some(queued) => self.handle(queued.command).await?,
                    None => self.begin_shutdown(None),
                },
                _ = changes.schedules.notified(), if !self.shutting_down => {
                    self.bot_schedules.restart_scan();
                    next_schedule=Some(tokio::time::Instant::now());
                },
                _ = async { if let Some(at)=next_schedule { tokio::time::sleep_until(at).await; } }, if !self.shutting_down && next_schedule.is_some() => {
                    next_schedule=self.tick_schedules().await?;
                },
                completed = self.bot_schedules.join(), if !self.bot_schedules.is_empty() => {
                    if let Some(completed) = completed {
                        self.finish_schedule(completed).await?;
                        self.bot_schedules.restart_scan();
                        next_schedule=Some(tokio::time::Instant::now());
                        self.settle_pending = true;
                    }
                },
                completed = self.background.join(), if !self.background.is_empty() => {
                    if let Some(completed) = completed? {
                        self.finish_background(completed).await?;
                        self.settle_pending = true;
                    }
                },
                completed = self.tasks.join_next_with_id(), if !self.tasks.is_empty() => {
                    if let Some(completed) = completed {
                        self.task_completed(completed).await?;
                        dispatch=true;
                    }
                },
                queued = commands.recv(), if !self.shutting_down => match queued {
                    Some(queued) => self.handle(queued.command).await?,
                    None => self.begin_shutdown(None),
                },
            }
        }
    }
    async fn handle(&mut self, command: Command) -> Result<()> {
        self.settle_pending = true;
        match command {
            Command::StartBackground {
                scope,
                title,
                work,
                origin,
                reply,
            } => {
                let result = self.start_background(scope, title, work, origin).await;
                let _ = reply.send(result);
            }
            Command::Compact {
                session_id,
                expected_revision,
                reply,
            } => {
                self.start_compaction(session_id, expected_revision, reply)
                    .await
            }

            Command::Shutdown { reply } => self.begin_shutdown(Some(reply)),
        }
        Ok(())
    }
    async fn start_background(
        &mut self,
        scope: BranchScope,
        title: String,
        work: BackgroundWork,
        origin: Option<(crate::session_publication::ExecutionId, ItemId)>,
    ) -> Result<uuid::Uuid> {
        let route = self.model.route.clone();
        let saturated = self.background.admission()?;
        let task = self
            .store
            .admit_background(scope, route, title, saturated, origin)
            .await?;
        let control = self.store.control.clone();
        let guarded: BackgroundWork = Box::new(move |token| {
            Box::pin(async move {
                if control.read().is_stopping_scope(task.session, task.root) {
                    token.cancel();
                    return Err(AshError::Cancelled);
                }
                work(token).await
            })
        });
        if let Err(error) = self.background.start(task, guarded) {
            self.store
                .finish_background(task, crate::session_publication::TaskPhase::Interrupted)
                .await?;
            return Err(error);
        }
        Ok(task.id)
    }

    async fn finish_background(&self, completed: BackgroundCompletion) -> Result<()> {
        use crate::{background::BackgroundOutcome, session_publication::TaskPhase};
        let phase = match completed.outcome {
            BackgroundOutcome::Finished => TaskPhase::Finished,
            BackgroundOutcome::Failed => TaskPhase::Failed,
            BackgroundOutcome::Cancelled => TaskPhase::Cancelled,
            BackgroundOutcome::Interrupted => TaskPhase::Interrupted,
        };
        self.store.finish_background(completed.task, phase).await
    }

    pub fn is_stopping(&self, session: &Session) -> bool {
        self.store.control.read().is_stopping(session)
    }
    pub(crate) fn at_capacity(&self) -> bool {
        self.active.len() >= 32
    }
    fn track_pending_stops(&mut self) {
        let pending = std::mem::take(&mut self.store.control.write().pending_stops);
        for scope in pending {
            self.track_stop(scope);
        }
    }

    fn track_stop(&mut self, id: SessionId) {
        #[cfg(target_os = "linux")]
        self.store.agent_terminals.cancel_scope(id);
        self.bot_schedules.cancel_bot(id);
        self.background.cancel_scope(id);
        self.stopping.insert(id);
        for (session, root, cancellation) in self.execution_scopes() {
            if session == id || root == id {
                cancellation.cancel();
            }
        }
        // Remove pending targets in settle(), using the durable scope relationship.
        self.settle_pending = true;
    }
    async fn settle(&mut self) -> Result<()> {
        let barriers = self.stopping.iter().copied().collect::<Vec<_>>();
        for scope in barriers {
            let (ids, active) = self.store.stop_members(scope).await?;
            if active
                || self.bot_schedules.has_running_for(scope)
                || self.background.has_root(scope)
                || ids.iter().any(|id| self.has_active(*id))
            {
                continue;
            }

            #[cfg(target_os = "linux")]
            if !crate::agent_terminal::wait_cleanup(self.store.agent_terminals.cancel_scope(scope))
                .await
            {
                tracing::warn!(%scope,"private terminal cleanup is still in progress during stop");
            }
            let completion = self.clear_stop(scope);
            self.complete_stop(scope, completion);
        }
        self.settle_drains().await;
        Ok(())
    }
    fn clear_stop(&self, scope: SessionId) -> Option<storage::StopCompletion> {
        let mut flags = self.store.control.write();
        flags.scopes.remove(&scope);
        flags.pending_stops.remove(&scope);
        flags.stop_settled.remove(&scope)
    }
    fn complete_stop(&mut self, scope: SessionId, completion: Option<storage::StopCompletion>) {
        if let Some(completion) = completion {
            completion.settled.cancel();
        }
        self.stopping.remove(&scope);
        self.store.input_changes.schedules.notify_one();
        self.store.input_changes.ready.notify_one();
    }
    async fn settle_drains(&self) {
        for (root, mut replies) in self.store.drain_waits.take() {
            replies.retain(|reply| !reply.is_closed());
            if replies.is_empty() {
                continue;
            }
            let busy = self.background.has_root(root)
                || self.execution_scopes().any(|(_, owner, _)| owner == root);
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
        self.store.control.write().shutdown = true;
        self.store.shutdown.cancel();
        drop(self.store.drain_waits.take());
        if reply.is_some() {
            self.shutdown_reply = reply;
        }
        #[cfg(target_os = "linux")]
        self.store.agent_terminals.cancel_all();
        self.bot_schedules.cancel_all();
        self.background.cancel_all();
        for (_, _, cancellation) in self.execution_scopes() {
            cancellation.cancel();
        }
    }
}
