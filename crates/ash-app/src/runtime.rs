use crate::{
    context,
    domain::{BranchAction, BranchPreparation},
    file_changes::{Recording, StoredFileChange},
    observation::{Observed, Watcher},
    storage::{self, Result, Store},
    AppConfig, BranchChange, Change, ModelList, Models, Observer, Project, Scope, Session,
    SessionView, Snapshot,
};
use ash_agent::{
    engine::{self, CommitRequest, Committer, EngineEvent, Events},
    Agent, AgentConfig, Profile, BASE_INSTRUCTIONS,
};
use ash_core::{
    AppError, AshError, BranchId, CancellationToken, Input, Message, MessageExecution, MessageId,
    MessageKind, MessageRef, MessageResult, MessageState, Part, PartBody, PartId, ProjectId, Role,
    SessionId, ToolContext, ToolOutput, Usage,
};
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot, OwnedSemaphorePermit, Semaphore},
    task::JoinSet,
    time::Instant,
};

pub(crate) type Reply<T> = oneshot::Sender<Result<T>>;
struct CompletedExecution {
    outcome: engine::Outcome,
    changes: Vec<StoredFileChange>,
}
pub(crate) struct Queued {
    pub command: Command,
    pub _bytes: Option<OwnedSemaphorePermit>,
}
pub(crate) enum Command {
    Projects {
        reply: Reply<Vec<Project>>,
    },
    RegisterProject {
        directory: PathBuf,
        name: Option<String>,
        reply: Reply<Project>,
    },
    UpdateProject {
        id: ProjectId,
        name: Option<String>,
        archived: bool,
        reply: Reply<Project>,
    },
    Sessions {
        project_id: Option<ProjectId>,
        root_id: Option<SessionId>,
        reply: Reply<Vec<SessionView>>,
    },
    CreateSession {
        id: SessionId,
        project_id: ProjectId,
        profile: Option<String>,
        model: Option<String>,
        reply: Reply<()>,
    },
    Session {
        id: SessionId,
        reply: Reply<SessionView>,
    },
    Message {
        id: MessageId,
        reply: Reply<Arc<Message>>,
    },
    FileChangePatch {
        id: MessageId,
        position: u32,
        reply: Reply<Option<String>>,
    },
    Send {
        branch_id: BranchId,
        message_id: MessageId,
        input: Input,
        in_reply_to: Option<MessageId>,
        reply: Reply<()>,
    },
    ReadSession {
        id: SessionId,
        reply: Reply<Snapshot>,
    },
    CopySession {
        source: SessionId,
        destination: SessionId,
        reply: Reply<()>,
    },
    Branch {
        session_id: SessionId,
        expected_revision: u64,
        action: BranchAction,
        reply: Reply<BranchChange>,
    },
    Withdraw {
        session_id: SessionId,
        message_id: MessageId,
        reply: Reply<()>,
    },
    Cancel {
        session_id: SessionId,
        message_id: MessageId,
        reply: Reply<()>,
    },
    Stop {
        root_id: SessionId,
        reply: Reply<()>,
    },
    Resume {
        root_id: SessionId,
        reply: Reply<()>,
    },
    Compact {
        session_id: SessionId,
        expected_revision: u64,
        reply: Reply<()>,
    },
    SetModel {
        session_id: SessionId,
        model: String,
        expected_revision: u64,
        reply: Reply<()>,
    },
    DeleteSession {
        session_id: SessionId,
        expected_revision: u64,
        reply: Reply<()>,
    },
    RenameSession {
        session_id: SessionId,
        title: String,
        expected_revision: u64,
        reply: Reply<()>,
    },
    SetMark {
        session_id: SessionId,
        mark: String,
        value: bool,
        expected_revision: u64,
        reply: Reply<()>,
    },
    SaveModels {
        config: crate::ModelConfiguration,
        reply: Reply<()>,
    },
    RefreshExtensions {
        skills: bool,
        mcp: bool,
        reply: Reply<()>,
    },
    AgentOverview {
        session_id: SessionId,
        message_id: MessageId,
        reply: Reply<Vec<ash_core::AgentSummary>>,
    },
    RefreshSkills {
        reply: Reply<()>,
    },
    Models {
        current: Option<String>,
        reply: Reply<ModelList>,
    },
    DefaultModel {
        model: String,
        reply: Reply<()>,
    },
    Observer {
        reply: Reply<Observer>,
    },
    Subscribe {
        observer: u64,
        registration: u64,
        scope: Scope,
        reply: Reply<()>,
    },
    Unsubscribe {
        observer: u64,
        registration: u64,
        reply: Reply<()>,
    },
    ReleaseObserver {
        observer: u64,
        reply: Reply<()>,
    },
    Drain {
        root_id: SessionId,
        reply: Reply<()>,
    },
    Shutdown {
        reply: Reply<()>,
    },
    Tool {
        context: ToolContext,
        name: &'static str,
        args: serde_json::Value,
        reply: Reply<ToolOutput>,
    },
}
impl Command {
    fn reject(self) {
        macro_rules! reject {
            ($r:expr) => {{
                let _ = $r.send(Err(AppError::StorageUnavailable.into()));
            }};
        }
        match self {
            Self::AgentOverview { reply, .. } => {
                reject!(reply)
            }
            Self::Projects { reply } => {
                reject!(reply)
            }
            Self::RegisterProject { reply, .. } | Self::UpdateProject { reply, .. } => {
                reject!(reply)
            }
            Self::Sessions { reply, .. } => {
                reject!(reply)
            }
            Self::Session { reply, .. } => {
                reject!(reply)
            }
            Self::Message { reply, .. } => {
                reject!(reply)
            }
            Self::FileChangePatch { reply, .. } => {
                reject!(reply)
            }
            Self::Branch { reply, .. } => {
                reject!(reply)
            }
            Self::ReadSession { reply, .. } => {
                reject!(reply)
            }
            Self::Models { reply, .. } => {
                reject!(reply)
            }
            Self::Observer { reply } => {
                reject!(reply)
            }
            Self::Tool { reply, .. } => {
                reject!(reply)
            }
            Self::CreateSession { reply, .. }
            | Self::Send { reply, .. }
            | Self::Withdraw { reply, .. }
            | Self::CopySession { reply, .. }
            | Self::Cancel { reply, .. }
            | Self::Stop { reply, .. }
            | Self::Resume { reply, .. }
            | Self::Compact { reply, .. }
            | Self::SetModel { reply, .. }
            | Self::DeleteSession { reply, .. }
            | Self::RenameSession { reply, .. }
            | Self::SetMark { reply, .. }
            | Self::DefaultModel { reply, .. }
            | Self::SaveModels { reply, .. }
            | Self::RefreshExtensions { reply, .. }
            | Self::RefreshSkills { reply }
            | Self::Subscribe { reply, .. }
            | Self::Unsubscribe { reply, .. }
            | Self::ReleaseObserver { reply, .. }
            | Self::Drain { reply, .. }
            | Self::Shutdown { reply } => {
                reject!(reply)
            }
        }
    }
}

struct PreparedExecution {
    agent: Agent,
    context: engine::Context,
    directory: PathBuf,
}

pub(crate) struct Resources {
    pub config: Arc<AppConfig>,
    pub sender: mpsc::WeakSender<Queued>,
    pub bytes: Arc<Semaphore>,
    pub(crate) mcp: Arc<crate::extensions::Mcp>,
    pub(crate) skills: Arc<crate::extensions::Skills>,
    instructions: Arc<ash_agent::Instructions>,
}
impl Resources {
    pub fn new(
        config: Arc<AppConfig>,
        sender: mpsc::WeakSender<Queued>,
        bytes: Arc<Semaphore>,
    ) -> Self {
        Self {
            mcp: Arc::new(crate::extensions::Mcp::new(config.clone())),
            skills: Arc::new(crate::extensions::Skills::new(config.clone())),
            instructions: Arc::new(ash_agent::Instructions::new(ash_core::user_agents_dir())),
            config,
            sender,
            bytes,
        }
    }
    async fn agent(&self, session: Session, project: Project, models: &Models) -> Result<Agent> {
        models
            .prepare(session.config.model.as_str())
            .map_err(|error| AshError::Config(error.to_string()))?;
        let limit = models
            .context_window(session.config.model.as_str())
            .map_err(|error| AshError::Config(error.to_string()))?;
        let extensions: Vec<Arc<dyn ash_core::Extension>> = vec![
            self.instructions.clone(),
            self.skills.clone(),
            self.mcp.clone(),
            Arc::new(crate::collaboration::Collaboration::new(
                self.sender.clone(),
                self.bytes.clone(),
                &session,
            )),
        ];
        tokio::task::spawn_blocking(move || {
            let agent = Agent::new(
                session.config.model.clone(),
                ash_tools::tools(project.directory.clone())?,
            )
            .configure(&session.config)?;
            Ok(agent
                .with_prompt_context(ash_agent::PromptContext::load(&project.directory)?)
                .with_max_context_tokens(limit)
                .with_extensions(extensions))
        })
        .await
        .map_err(|error| AshError::Config(error.to_string()))?
    }
    async fn prepare_execution(
        &self,
        store: &Store,
        session: Session,
        models: &Models,
        message: &Message,
    ) -> Result<PreparedExecution> {
        let route = session.config.model.as_str().to_owned();
        let project = store.project(session.project_id).await?;
        let directory = project.directory.clone();
        let agent = self.agent(session, project, models).await?;
        let protocol = models
            .continuation_protocol(&route)
            .map_err(|e| AshError::Config(e.to_string()))?;
        let model = models
            .api_model(&route)
            .map_err(|e| AshError::Config(e.to_string()))?;
        let context = context::load(
            store,
            message.branch_id,
            (message.kind() == MessageKind::Normal).then_some(message.id),
            &route,
            protocol,
            &model,
        )
        .await?;
        Ok(PreparedExecution {
            agent,
            context,
            directory,
        })
    }

    async fn begin_recording(
        &self,
        directory: &Path,
        message: &Message,
        cancellation: &CancellationToken,
        shutdown: CancellationToken,
    ) -> Option<Arc<Recording>> {
        if message.role() != Role::Assistant {
            return None;
        }
        tokio::select! {
            result = Recording::begin(&self.config.data_dir, directory, message.id, shutdown) => {
                result.inspect_err(|error| {
                    tracing::warn!(%error, "file change snapshot skipped");
                }).ok()
            }
            _ = cancellation.cancelled() => None,
        }
    }
}
pub(crate) struct Active {
    pub message: Arc<Message>,
    pub temporary_parts: Vec<Part>,
    pub live_usage: Usage,
    pub session: Session,
    pub cancellation: CancellationToken,
    pub task_id: tokio::task::Id,
    pub compact_reply: Option<Reply<()>>,
}
impl Active {
    fn current_step(&self) -> Option<&Part> {
        self.temporary_parts
            .iter()
            .rev()
            .chain(self.message.parts.iter().rev())
            .find(|part| {
                !matches!(
                    part.body,
                    PartBody::Context { .. } | PartBody::ContextBaseline { .. }
                )
            })
    }

    fn update_tail(&mut self, parts: Vec<Part>, usage: Usage) -> bool {
        let changed = step_changed(
            self.current_step(),
            parts
                .iter()
                .rev()
                .chain(self.message.parts.iter().rev())
                .find(|part| {
                    !matches!(
                        part.body,
                        PartBody::Context { .. } | PartBody::ContextBaseline { .. }
                    )
                }),
        );
        self.temporary_parts = parts;
        self.live_usage = usage;
        changed
    }

    fn update_tool(&mut self, part: Part) -> bool {
        let index = self.temporary_parts.iter().position(|p| p.id == part.id);
        let changed = index.is_none_or(|i| i + 1 == self.temporary_parts.len())
            && step_changed(self.current_step(), Some(&part));
        if let Some(index) = index {
            self.temporary_parts[index] = part;
        } else {
            self.temporary_parts.push(part);
        }
        changed
    }
}

fn step_changed(previous: Option<&Part>, current: Option<&Part>) -> bool {
    use std::mem::discriminant;
    match (previous, current) {
        (Some(previous), Some(current)) if previous.id == current.id => {
            match (&previous.body, &current.body) {
                (PartBody::Tool { progress: a, .. }, PartBody::Tool { progress: b, .. }) => {
                    discriminant(a) != discriminant(b)
                }
                (PartBody::Summary { progress: a }, PartBody::Summary { progress: b }) => {
                    discriminant(a) != discriminant(b)
                }
                (a, b) => discriminant(a) != discriminant(b),
            }
        }
        (None, None) => false,
        _ => true,
    }
}

/// The map key identifies the reserved input; owner identifies its execution.
pub(crate) struct Reservation {
    pub owner: MessageId,
    pub part_id: PartId,
    pub input: Arc<Message>,
}
struct BranchPending {
    action: BranchAction,
    reply: Reply<BranchChange>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WaitKind {
    Reply,
    Cancel,
}
pub(crate) struct RequestWait {
    pub context: ToolContext,
    pub request_id: MessageId,
    pub kind: WaitKind,
    pub reply: Reply<ToolOutput>,
}
pub(crate) enum DeleteReply {
    App(Reply<()>),
    Tool(Reply<ToolOutput>),
}
impl DeleteReply {
    fn send(self, result: Result<()>) {
        match self {
            Self::App(reply) => {
                let _ = reply.send(result);
            }
            Self::Tool(reply) => {
                let _ = reply.send(result.map(|()| ToolOutput::default()));
            }
        }
    }
}
/// Keeps eligibility, fair iteration and wakeups in sync.
#[derive(Default)]
pub(crate) struct Scheduler {
    enabled: BTreeSet<SessionId>,
    activated: BTreeSet<SessionId>,
    order: VecDeque<SessionId>,
    pending: bool,
}
impl Scheduler {
    pub(crate) fn enable(&mut self, id: SessionId) {
        self.activated.insert(id);
        if self.enabled.insert(id) {
            self.order.push_back(id);
        }
        self.wake();
    }
    fn pause(&mut self, id: SessionId) {
        self.activated.remove(&id);
        self.disable(id);
    }
    pub(crate) fn can_wake(&self, id: &SessionId) -> bool {
        self.activated.contains(id)
    }
    fn disable(&mut self, id: SessionId) {
        self.enabled.remove(&id);
        self.order.retain(|v| *v != id);
    }
    pub(crate) fn is_enabled(&self, id: &SessionId) -> bool {
        self.enabled.contains(id)
    }
    fn wake(&mut self) {
        self.pending = true;
    }
    fn take_pending(&mut self) -> bool {
        std::mem::take(&mut self.pending)
    }
    fn len(&self) -> usize {
        self.order.len()
    }
    fn next(&mut self) -> Option<SessionId> {
        let id = self.order.pop_front()?;
        self.order.push_back(id);
        Some(id)
    }
    fn clear(&mut self) {
        self.activated.clear();
        self.enabled.clear();
        self.order.clear();
        self.pending = false;
    }
}

pub(crate) struct Runtime {
    pub store: Store,
    pub resources: Arc<Resources>,
    pub selected: String,
    models: Arc<Models>,
    pub active: HashMap<SessionId, Active>,
    pub(crate) scheduler: Scheduler,
    pub stopping: HashMap<SessionId, Vec<Reply<()>>>,
    pub reservations: HashMap<MessageId, Reservation>,
    pub waits: Vec<RequestWait>,
    pub notified: HashSet<MessageId>,
    drains: Vec<(SessionId, Reply<()>)>,
    deletions: HashMap<SessionId, DeleteReply>,
    watchers: HashMap<u64, Watcher>,
    next_observer: u64,
    tasks: JoinSet<CompletedExecution>,
    events: mpsc::Sender<EngineEvent>,
    event_receiver: mpsc::Receiver<EngineEvent>,
    dirty_messages: HashSet<MessageId>,
    next_message_update: Option<Instant>,
    branch_pending: HashMap<SessionId, BranchPending>,
    limits: engine::Limits,
    shutting_down: bool,
    snapshot_shutdown: CancellationToken,
    shutdown_reply: Option<Reply<()>>,
    settle_pending: bool,
}
impl Runtime {
    pub fn new(
        store: Store,
        resources: Arc<Resources>,
        selected: String,
        models: Arc<Models>,
    ) -> Self {
        let (events, event_receiver) = mpsc::channel(64);
        Self {
            store,
            resources,
            selected,
            models,
            active: HashMap::new(),
            scheduler: Scheduler::default(),
            stopping: HashMap::new(),
            reservations: HashMap::new(),
            waits: Vec::new(),
            notified: HashSet::new(),
            drains: Vec::new(),
            deletions: HashMap::new(),
            watchers: HashMap::new(),
            next_observer: 0,
            tasks: JoinSet::new(),
            events,
            event_receiver,
            dirty_messages: HashSet::new(),
            next_message_update: None,
            branch_pending: HashMap::new(),
            limits: engine::Limits {
                models: Arc::new(Semaphore::new(8)),
                tools: Arc::new(Semaphore::new(16)),
            },
            shutting_down: false,
            snapshot_shutdown: CancellationToken::new(),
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
        commands.close();
        controls.close();
        while let Ok(queued) = commands.try_recv() {
            queued.command.reject();
        }
        while let Ok(queued) = controls.try_recv() {
            queued.command.reject();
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
        self.watchers.clear();
        self.resources.mcp.close().await;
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
        loop {
            if !self.shutting_down && self.scheduler.take_pending() {
                self.dispatch().await?;
            }
            if self.settle_pending {
                self.settle_pending = false;
                self.settle().await?;
            }
            if self.shutting_down && self.tasks.is_empty() {
                return Ok(());
            }
            let deadline = self.next_message_update;
            tokio::select! {
                queued = controls.recv(), if !self.shutting_down => match queued {
                    Some(queued) => self.handle(queued.command).await?,
                    None => self.begin_shutdown(None),
                },
                event = self.event_receiver.recv() => {
                    if let Some(event) = event {
                        self.engine_event(event).await?;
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
                    if self.next_message_update.is_some_and(|at| at <= Instant::now()) {
                        self.flush_messages();
                    }
                }
            }
        }
    }
    async fn handle(&mut self, command: Command) -> Result<()> {
        self.settle_pending = true;
        match command {
            Command::Projects { reply } => {
                let _ = reply.send(self.store.projects().await);
            }
            Command::RegisterProject {
                directory,
                name,
                reply,
            } => {
                let result = self.store.register_project(directory, name).await;
                if let Ok(project) = &result {
                    self.publish(
                        Change::Project {
                            project: project.clone(),
                        },
                        None,
                    );
                }
                let _ = reply.send(result);
            }
            Command::UpdateProject {
                id,
                name,
                archived,
                reply,
            } => {
                let result = self.store.update_project(id, name, archived).await;
                if let Ok(project) = &result {
                    self.publish(
                        Change::Project {
                            project: project.clone(),
                        },
                        None,
                    );
                }
                let _ = reply.send(result);
            }
            Command::Sessions {
                project_id,
                root_id,
                reply,
            } => {
                let result = self.views(project_id, root_id).await;
                let _ = reply.send(result);
            }
            Command::CreateSession {
                id,
                project_id,
                profile,
                model,
                reply,
            } => {
                let result = self
                    .create_session(id, project_id, None, profile, model)
                    .await;
                let _ = reply.send(result);
            }
            Command::Session { id, reply } => {
                let _ = reply.send(self.view(id).await);
            }
            Command::Message { id, reply } => {
                let _ = reply.send(self.store.message(id).await);
            }
            Command::FileChangePatch {
                id,
                position,
                reply,
            } => {
                let _ = reply.send(self.store.file_change_patch(id, position).await);
            }
            Command::ReadSession { id, reply } => {
                let _ = reply.send(self.snapshot(Scope::Session { session_id: id }).await);
            }
            Command::CopySession {
                source,
                destination,
                reply,
            } => {
                let result = self.store.copy_session(source, destination).await;
                let result = if result.is_ok() {
                    self.publish_session(destination).await
                } else {
                    result
                };
                let _ = reply.send(result);
            }
            Command::Branch {
                session_id,
                expected_revision,
                action,
                reply,
            } => {
                self.begin_branch(session_id, expected_revision, action, reply)
                    .await
            }
            Command::Send {
                branch_id,
                message_id,
                input,
                in_reply_to,
                reply,
            } => {
                let result = async {
                    let branch = self.store.branch(branch_id).await?;
                    self.send_input(
                        branch.session_id,
                        message_id,
                        input,
                        in_reply_to,
                        None,
                        Some(branch_id),
                    )
                    .await
                }
                .await;
                let _ = reply.send(result);
            }
            Command::Withdraw {
                session_id,
                message_id,
                reply,
            } => {
                let result = self.withdraw(session_id, message_id).await;
                let _ = reply.send(result);
            }
            Command::Cancel {
                session_id,
                message_id,
                reply,
            } => {
                let result = self.cancel(session_id, message_id).await;
                let _ = reply.send(result);
            }
            Command::Stop { root_id, reply } => {
                if let Err((error, reply)) = self.stop(root_id, reply).await {
                    let _ = reply.send(Err(error));
                }
            }
            Command::Resume { root_id, reply } => {
                let result = self.resume(root_id).await;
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
            Command::SetModel {
                session_id,
                model,
                expected_revision,
                reply,
            } => {
                let result = self.set_model(session_id, model, expected_revision).await;
                let _ = reply.send(result);
            }
            Command::DeleteSession {
                session_id,
                expected_revision,
                reply,
            } => {
                self.delete_session(session_id, expected_revision, DeleteReply::App(reply))
                    .await;
            }
            Command::RenameSession {
                session_id,
                title,
                expected_revision,
                reply,
            } => {
                let result = self
                    .rename_session(session_id, title, expected_revision)
                    .await;
                let _ = reply.send(result);
            }
            Command::SetMark {
                session_id,
                mark,
                value,
                expected_revision,
                reply,
            } => {
                let result = self
                    .set_mark(session_id, mark, value, expected_revision)
                    .await;
                let _ = reply.send(result);
            }
            Command::SaveModels { config, reply } => {
                let result = self.save_models(config).await;
                let _ = reply.send(result);
            }
            Command::AgentOverview {
                session_id,
                message_id,
                reply,
            } => {
                let result = self.agent_overview(session_id, message_id).await;
                let _ = reply.send(result);
            }
            Command::RefreshExtensions { skills, mcp, reply } => {
                if skills {
                    self.resources.skills.refresh();
                }
                if mcp {
                    self.resources.mcp.refresh();
                }
                let _ = reply.send(Ok(()));
            }
            Command::RefreshSkills { reply } => {
                self.resources.skills.refresh();
                let _ = reply.send(Ok(()));
            }
            Command::Models { current, reply } => {
                let current = current.unwrap_or_else(|| self.selected.clone());
                let _ = reply.send(Ok(ModelList {
                    choices: self.models.choices(&current, &[]),
                    current,
                }));
            }
            Command::DefaultModel { model, reply } => {
                let result = self.set_default(model).await;
                let _ = reply.send(result);
            }
            Command::Observer { reply } => {
                self.next_observer += 1;
                let id = self.next_observer;
                let (watcher, receiver) = Watcher::new();
                self.watchers.insert(id, watcher);
                let _ = reply.send(Ok(Observer { id, receiver }));
            }
            Command::Subscribe {
                observer,
                registration,
                scope,
                reply,
            } => {
                let result = self.subscribe(observer, registration, scope).await;
                let _ = reply.send(result);
            }
            Command::Unsubscribe {
                observer,
                registration,
                reply,
            } => {
                if let Some(watcher) = self.watchers.get_mut(&observer) {
                    watcher.scopes.remove(&registration);
                }
                let _ = reply.send(Ok(()));
            }
            Command::ReleaseObserver { observer, reply } => {
                self.watchers.remove(&observer);
                let _ = reply.send(Ok(()));
            }
            Command::Drain { root_id, reply } => match self.store.session(root_id).await {
                Ok(session) if session.parent_id.is_none() => self.drains.push((root_id, reply)),
                Ok(_) => {
                    let _ = reply.send(Err(AppError::Forbidden.into()));
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            },
            Command::Shutdown { reply } => self.begin_shutdown(Some(reply)),
            Command::Tool {
                context,
                name,
                args,
                reply,
            } => self.tool(context, name, args, reply).await,
        }
        Ok(())
    }
    pub async fn view(&self, id: SessionId) -> Result<SessionView> {
        let session = self.store.session(id).await?;
        let active_message_id = self.active.get(&id).map(|v| v.message.id);
        let stopping = self.is_stopping(&session);
        let current_step = match self.active.get(&id) {
            Some(active) => active.current_step().cloned(),
            None => self.store.head_part(id).await?,
        };
        Ok(SessionView {
            session,
            active_message_id,
            last_result: self.store.last_result(id).await?,
            queued: self.store.queued_count(id).await?,
            dispatch_enabled: self.scheduler.is_enabled(&id),
            stopping,
            usage: self.store.usage(id).await?,
            current_step,
        })
    }
    async fn views(
        &self,
        project: Option<ProjectId>,
        root: Option<SessionId>,
    ) -> Result<Vec<SessionView>> {
        let sessions = self.store.sessions(project, root).await?;
        let mut result = Vec::new();
        for session in sessions {
            result.push(self.view(session.id).await?);
        }
        Ok(result)
    }
    pub fn is_stopping(&self, session: &Session) -> bool {
        self.shutting_down
            || self.branch_pending.contains_key(&session.id)
            || self.stopping.contains_key(&session.id)
            || self.stopping.contains_key(&session.root_id)
    }
    pub async fn create_session(
        &mut self,
        id: SessionId,
        project_id: ProjectId,
        parent: Option<SessionId>,
        profile: Option<String>,
        model: Option<String>,
    ) -> Result<()> {
        let session = self
            .new_session(id, project_id, parent, profile, model)
            .await?;
        self.store.create_session(session).await?;
        self.publish_session(id).await
    }
    pub(crate) async fn new_session(
        &self,
        id: SessionId,
        project_id: ProjectId,
        parent: Option<SessionId>,
        profile: Option<String>,
        model: Option<String>,
    ) -> Result<Session> {
        let config = AgentConfig::new(
            ash_core::ModelId::new(model.unwrap_or_else(|| self.selected.clone())),
            Some(Profile::builtin(
                profile.as_deref().unwrap_or(&self.resources.config.profile),
            )?),
            Some(BASE_INSTRUCTIONS.into()),
        );
        self.models
            .context_window(config.model.as_str())
            .map_err(|e| AshError::Config(e.to_string()))?;
        let root = if let Some(parent) = parent {
            let value = self.store.session(parent).await?;
            if self.is_stopping(&value) {
                return Err(AppError::Busy.into());
            }
            value.root_id
        } else {
            id
        };
        let created_at = storage::now();
        Ok(Session {
            id,
            project_id,
            parent_id: parent,
            root_id: root,
            selected_branch_id: BranchId::new(),
            name: if parent.is_none() {
                "root".into()
            } else {
                format!("agent-{}", &id.to_string()[..8])
            },
            title: None,
            config,
            archived: false,
            revision: 0,
            origin: None,
            updated_at: created_at.clone(),
            created_at,
        })
    }
    pub async fn send_input(
        &mut self,
        session_id: SessionId,
        message_id: MessageId,
        input: Input,
        in_reply_to: Option<MessageId>,
        source: Option<ToolContext>,
        branch: Option<BranchId>,
    ) -> Result<()> {
        input.validate()?;
        let session = self.store.session(session_id).await?;
        let source = if let Some(context) = source {
            self.validate_context(&context)?;
            self.authorize_message(&context, &session).await?;
            Some(MessageRef {
                session_id: context.session_id,
                message_id: context.message_id,
                part_id: Some(context.part_id),
            })
        } else {
            None
        };
        let reply_to = if let Some(id) = in_reply_to {
            Some(self.store.message(id).await?.reference(None))
        } else {
            None
        };
        if let Some(existing) = match self.store.message(message_id).await {
            Ok(m) => Some(m),
            Err(AshError::App(AppError::NotFound)) => None,
            Err(error) => return Err(error),
        } {
            return if existing.session_id == session_id
                && branch.is_none_or(|b| existing.branch_id == b)
                && existing.role() == Role::User
                && existing.input_content() == input
                && existing.source == source
                && existing.reply_to == reply_to
            {
                Ok(())
            } else {
                Err(AppError::Conflict.into())
            };
        }
        if branch.is_some_and(|b| b != session.selected_branch_id) {
            return Err(AppError::Conflict.into());
        }
        if self.is_stopping(&session) {
            return Err(AppError::Busy.into());
        }
        let (message, fresh) = self
            .store
            .send(
                session.selected_branch_id,
                message_id,
                input,
                source,
                reply_to,
            )
            .await?;
        if fresh {
            self.scheduler.enable(session_id);
            self.publish(Change::MessageUpsert { message }, Some(&session));
            self.publish_session(session_id).await?;
        }
        Ok(())
    }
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
    async fn resolve_model(&mut self, mut session: Session) -> Result<Session> {
        if self
            .models
            .context_window(session.config.model.as_str())
            .is_err()
        {
            session.config.model = ash_core::ModelId::new(self.selected.clone());
            let revision = session.revision;
            let id = session.id;
            self.store.update_session(session, revision).await?;
            // A removed model falls back on the next execution, preserving active snapshots.
            let updated = self.store.session(id).await?;
            self.publish_session(updated.id).await?;
            return Ok(updated);
        }
        Ok(session)
    }
    fn at_capacity(&self) -> bool {
        let waiting = self
            .waits
            .iter()
            .filter(|wait| wait.kind == WaitKind::Reply)
            .map(|wait| wait.context.session_id)
            .collect::<HashSet<_>>()
            .len();
        self.active.len() >= 64 || self.active.len().saturating_sub(waiting) >= 32
    }
    async fn dispatch(&mut self) -> Result<()> {
        let count = self.scheduler.len();
        for _ in 0..count {
            if self.at_capacity() {
                break;
            }
            let Some(id) = self.scheduler.next() else {
                break;
            };
            if self.active.contains_key(&id) {
                continue;
            }
            let session = self.store.session(id).await?;
            if self.is_stopping(&session) {
                self.scheduler.pause(id);
                continue;
            }
            let session = self.resolve_model(session).await?;
            let reserved = self.reservations.keys().copied().collect();
            let Some((input, message)) = self
                .store
                .claim(session.selected_branch_id, reserved)
                .await?
            else {
                if self.store.queued_count(id).await? == 0 {
                    self.scheduler.disable(id);
                    self.publish_session(id).await?;
                    self.settle_pending = true;
                }
                continue;
            };
            // The claim transaction is already durable. This pause exists only so a
            // fault-injection subprocess can be killed before the turn task is spawned.
            Self::pause_after_claim().await;
            self.start(session.clone(), message.clone(), None).await;
            self.publish(Change::MessageUpsert { message: input }, Some(&session));
            self.publish(Change::MessageUpsert { message }, Some(&session));
            self.publish(
                Change::Branch {
                    branch: self.store.branch(session.selected_branch_id).await?,
                },
                Some(&session),
            );
            self.publish_session(id).await?;
        }
        Ok(())
    }
    async fn start(
        &mut self,
        session: Session,
        message: Arc<Message>,
        compact_reply: Option<Reply<()>>,
    ) {
        let resources = self.resources.clone();
        let models = self.models.clone();
        let store = self.store.clone();
        let events = self.events.clone();
        let limits = self.limits.clone();
        let cancellation = CancellationToken::new();
        let cancel = cancellation.clone();
        let snapshot_shutdown = self.snapshot_shutdown.clone();
        let saved = session.clone();
        let running = message.clone();
        let handle = self.tasks.spawn(async move {
            let committer = Committer::new(running.id, events.clone());
            let route = saved.config.model.as_str().to_owned();
            let setup = resources.prepare_execution(&store, saved, &models, &running);
            let setup = tokio::select! {
                result = setup => result,
                _ = cancel.cancelled() => Err(AshError::Cancelled),
            };
            let outcome = match setup {
                Ok(PreparedExecution {
                    agent,
                    context,
                    directory,
                }) if !cancel.is_cancelled() => {
                    let recording = resources
                        .begin_recording(&directory, &running, &cancel, snapshot_shutdown)
                        .await;
                    let agent = if let Some(recording) = recording.as_ref() {
                        recording.wrap_write_and_edit(agent)
                    } else {
                        agent
                    };
                    let outcome = engine::run(
                        models,
                        agent,
                        context,
                        engine::Execution {
                            session_id: running.session_id,
                            kind: running.kind(),
                            committer,
                            events: Events::new(running.id, route, events),
                            cancellation: cancel,
                            limits,
                        },
                    )
                    .await;
                    let changes = match recording {
                        Some(recording) => recording.collect_changes().await,
                        None => None,
                    };
                    return CompletedExecution {
                        outcome,
                        changes: changes.unwrap_or_default(),
                    };
                }
                Ok(_) | Err(AshError::Cancelled) => {
                    committer.finish(MessageResult::Cancelled, Usage::default())
                }
                Err(error) => {
                    committer.finish(MessageResult::Failed(error.to_string()), Usage::default())
                }
            };
            CompletedExecution {
                outcome,
                changes: Vec::new(),
            }
        });
        self.active.insert(
            session.id,
            Active {
                live_usage: message.usage(),
                message,
                temporary_parts: Vec::new(),
                session,
                cancellation,
                task_id: handle.id(),
                compact_reply,
            },
        );
    }
    async fn engine_event(&mut self, event: EngineEvent) -> Result<()> {
        let changed_session = match event {
            EngineEvent::Commit(request) => return self.commit(request).await,
            EngineEvent::Tail {
                message_id,
                parts,
                usage,
            } => {
                let Some(active) = self
                    .active
                    .values_mut()
                    .find(|a| a.message.id == message_id)
                else {
                    return Ok(());
                };
                let changed = active.update_tail(parts, usage);
                self.dirty_messages.insert(message_id);
                changed.then_some(active.session.id)
            }
            EngineEvent::Tool { message_id, part } => {
                let Some(active) = self
                    .active
                    .values_mut()
                    .find(|a| a.message.id == message_id)
                else {
                    return Ok(());
                };
                let changed = active.update_tool(*part);
                self.dirty_messages.insert(message_id);
                changed.then_some(active.session.id)
            }
        };
        self.schedule_update();
        if let Some(id) = changed_session {
            self.publish_session(id).await?;
        }
        Ok(())
    }
    async fn commit(&mut self, request: CommitRequest) -> Result<()> {
        self.settle_pending = true;
        let Some(session) = self
            .active
            .values()
            .find(|a| a.message.id == request.message_id)
            .map(|a| a.session.clone())
        else {
            let _ = request.reply.send(Err(AppError::Conflict.into()));
            return Ok(());
        };
        let part_ids: HashSet<_> = request.parts.iter().map(|p| p.id).collect();
        let consumed = self
            .reservations
            .values()
            .filter(|r| r.owner == request.message_id && part_ids.contains(&r.part_id))
            .map(|r| (r.input.id, r.part_id))
            .collect::<Vec<_>>();
        match self
            .store
            .confirm(
                request.message_id,
                request.parts,
                request.usage,
                consumed.clone(),
            )
            .await
        {
            Ok(message) => {
                self.reservations
                    .retain(|_, r| r.owner != request.message_id || !part_ids.contains(&r.part_id));
                if let Some(active) = self.active.get_mut(&session.id) {
                    active.message = message.clone();
                    active.temporary_parts.clear();
                    active.live_usage = message.usage();
                }
                self.dirty_messages.remove(&request.message_id);
                self.publish(
                    Change::MessageUpsert {
                        message: message.clone(),
                    },
                    Some(&session),
                );
                for (id, _) in consumed {
                    let input = self.store.message(id).await?;
                    self.publish(Change::MessageUpsert { message: input }, Some(&session));
                }
                self.publish_session(session.id).await?;
                let _ = request.reply.send(Ok(message));
                self.scheduler.wake();
            }
            Err(error) => {
                let _ = request.reply.send(Err(error));
            }
        }
        Ok(())
    }
    async fn completed(
        &mut self,
        result: std::result::Result<(tokio::task::Id, CompletedExecution), tokio::task::JoinError>,
    ) -> Result<()> {
        self.settle_pending = true;
        let (task_id, completed) = match result {
            Ok(completed) => completed,
            Err(error) => {
                let active = self
                    .active
                    .values()
                    .find(|a| a.task_id == error.id())
                    .ok_or(AppError::Conflict)?;
                (
                    error.id(),
                    CompletedExecution {
                        outcome: engine::Outcome {
                            message_id: active.message.id,
                            result: MessageResult::Failed(format!(
                                "execution task failed: {error}"
                            )),
                            usage: active.live_usage,
                        },
                        changes: Vec::new(),
                    },
                )
            }
        };
        let CompletedExecution { outcome, changes } = completed;
        let id = self
            .active
            .iter()
            .find(|(_, a)| a.task_id == task_id && a.message.id == outcome.message_id)
            .map(|(id, _)| *id)
            .ok_or(AppError::Conflict)?;
        let active = self.active.remove(&id).ok_or(AppError::Conflict)?;
        let message = self
            .store
            .finish(outcome.message_id, outcome.result, outcome.usage, changes)
            .await?;
        if message.result().is_some_and(MessageResult::pauses_queue) {
            self.scheduler.pause(id);
        }
        self.reservations.retain(|_, r| r.owner != message.id);
        self.dirty_messages.remove(&message.id);
        self.publish(
            Change::MessageUpsert {
                message: message.clone(),
            },
            Some(&active.session),
        );
        self.publish_session(id).await?;
        if let Some(reply) = active.compact_reply {
            let result = match message.result() {
                Some(MessageResult::Failed(error)) => Err(AshError::Config(error.clone())),
                Some(MessageResult::Cancelled) => Err(AshError::Cancelled),
                _ => Ok(()),
            };
            let _ = reply.send(result);
        }
        self.scheduler.wake();
        Ok(())
    }
    fn schedule_update(&mut self) {
        if self.next_message_update.is_none() && !self.dirty_messages.is_empty() {
            self.next_message_update = Some(Instant::now() + Duration::from_millis(50));
        }
    }
    fn active_view(active: &Active) -> Arc<Message> {
        if active.temporary_parts.is_empty() && active.live_usage == active.message.usage() {
            return active.message.clone();
        }
        let mut message = (*active.message).clone();
        match &mut message.state {
            MessageState::Assistant {
                execution: MessageExecution::Running { usage, .. },
            }
            | MessageState::Compaction {
                execution: MessageExecution::Running { usage, .. },
            } => *usage = active.live_usage,
            _ => {}
        }
        message.parts.extend(active.temporary_parts.iter().cloned());
        Arc::new(message)
    }
    fn flush_messages(&mut self) {
        self.next_message_update = None;
        for id in std::mem::take(&mut self.dirty_messages) {
            if let Some((message, session)) = self
                .active
                .values()
                .find(|a| a.message.id == id)
                .map(|active| (Self::active_view(active), active.session.clone()))
            {
                self.publish(Change::MessageUpsert { message }, Some(&session));
            }
        }
    }
    pub fn publish(&mut self, change: Change, session: Option<&Session>) {
        let change = Arc::new(change);
        self.watchers.retain(|_, watcher| {
            if watcher.sender.is_closed() {
                return false;
            }
            let registrations = watcher.matching(
                &change,
                session.map(|s| s.project_id),
                session.map(|s| s.id),
                session.map(|s| s.root_id),
            );
            registrations.is_empty()
                || watcher
                    .send(Observed::Change {
                        registrations,
                        change: change.clone(),
                    })
                    .is_ok()
        });
    }
    pub async fn publish_session(&mut self, id: SessionId) -> Result<()> {
        let view = self.view(id).await?;
        let session = view.session.clone();
        self.publish(
            Change::Session {
                view: Box::new(view),
            },
            Some(&session),
        );
        Ok(())
    }
    async fn subscribe(&mut self, observer: u64, registration: u64, scope: Scope) -> Result<()> {
        let watcher = self.watchers.get(&observer).ok_or(AppError::NotFound)?;
        if watcher.scopes.contains_key(&registration) {
            return Err(AppError::Overloaded.into());
        }
        let snapshot = self.snapshot(scope.clone()).await?;
        let watcher = self.watchers.get_mut(&observer).ok_or(AppError::NotFound)?;
        let root = snapshot
            .sessions
            .iter()
            .find(|v| matches!(&scope, Scope::Session {session_id} if *session_id==v.session.id))
            .map(|v| v.session.root_id);
        watcher.scopes.insert(registration, (scope, root));
        if let Err(error) = watcher.send(Observed::Snapshot {
            registration,
            snapshot,
        }) {
            self.watchers.remove(&observer);
            return Err(error);
        }
        Ok(())
    }
    async fn snapshot(&self, scope: Scope) -> Result<Snapshot> {
        let mut snapshot = Snapshot {
            scope: scope.clone(),
            projects: Vec::new(),
            sessions: Vec::new(),
            branches: Vec::new(),
            messages: Vec::new(),
        };
        match scope {
            Scope::Projects => snapshot.projects = self.store.projects().await?,
            Scope::Project { project_id } => {
                snapshot
                    .projects
                    .push(self.store.project(project_id).await?);
                snapshot.sessions = self.views(Some(project_id), None).await?;
            }
            Scope::Session { session_id } => {
                let session = self.store.session(session_id).await?;
                snapshot.sessions = self.views(None, Some(session.root_id)).await?;
                snapshot.branches = self.store.branches(session_id).await?;
                snapshot.messages = self.store.history(session.selected_branch_id).await?;
                snapshot
                    .messages
                    .extend(self.store.pending(session.selected_branch_id).await?);
                let ids: HashSet<_> = snapshot.messages.iter().map(|m| m.id).collect();
                snapshot.messages.extend(
                    self.store
                        .communications(session.root_id)
                        .await?
                        .into_iter()
                        .filter(|m| !ids.contains(&m.id)),
                );
                for message in &mut snapshot.messages {
                    if let Some(active) = self
                        .active
                        .get(&message.session_id)
                        .filter(|a| a.message.id == message.id)
                    {
                        *message = Self::active_view(active);
                    }
                }
            }
        }
        Ok(snapshot)
    }
    async fn withdraw(&mut self, session_id: SessionId, message_id: MessageId) -> Result<()> {
        if self.reservations.contains_key(&message_id)
            || self.branch_pending.contains_key(&session_id)
        {
            return Err(AppError::Busy.into());
        }
        let message = self.store.withdraw(session_id, message_id).await?;
        let session = self.store.session(session_id).await?;
        self.publish(Change::MessageUpsert { message }, Some(&session));
        self.publish_session(session_id).await?;
        self.scheduler.wake();
        Ok(())
    }
    async fn cancel(&mut self, session_id: SessionId, message_id: MessageId) -> Result<()> {
        let message = self.store.message(message_id).await?;
        if message.session_id != session_id {
            return Err(AppError::NotFound.into());
        }
        if let Some(active) = self
            .active
            .get(&session_id)
            .filter(|a| a.message.id == message_id)
        {
            active.cancellation.cancel();
        }
        Ok(())
    }
    async fn begin_branch(
        &mut self,
        session_id: SessionId,
        revision: u64,
        action: BranchAction,
        reply: Reply<BranchChange>,
    ) {
        let prepared = async {
            let session = self.store.session(session_id).await?;
            if self.is_stopping(&session) {
                return Err(AppError::Busy.into());
            }
            self.store
                .prepare_branch(session_id, action.clone(), revision)
                .await
        }
        .await;
        match prepared {
            Ok(BranchPreparation::Replay) => {
                let result = if let BranchAction::Edit { user, .. } = action {
                    match self.store.message(user).await {
                        Ok(user) => {
                            self.snapshot(Scope::Session { session_id })
                                .await
                                .map(|snapshot| BranchChange {
                                    snapshot,
                                    draft: Some(user.input_content()),
                                })
                        }
                        Err(error) => Err(error),
                    }
                } else {
                    self.snapshot(Scope::Session { session_id })
                        .await
                        .map(|snapshot| BranchChange {
                            snapshot,
                            draft: None,
                        })
                };
                let _ = reply.send(result);
            }
            Ok(BranchPreparation::Apply) => {
                self.scheduler.pause(session_id);
                self.branch_pending
                    .insert(session_id, BranchPending { action, reply });
                if let Some(active) = self.active.get(&session_id) {
                    active.cancellation.cancel();
                }
                self.settle_pending = true;
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }
    async fn settle_branches(&mut self) -> Result<()> {
        let ready = self
            .branch_pending
            .keys()
            .filter(|id| !self.active.contains_key(id))
            .copied()
            .collect::<Vec<_>>();
        for session_id in ready {
            let Some(pending) = self.branch_pending.remove(&session_id) else {
                continue;
            };
            let result = async {
                let revision = self.store.session(session_id).await?.revision;
                let draft = match pending.action {
                    BranchAction::Fork { branch_id, after } => {
                        self.store
                            .fork(session_id, branch_id, after, revision)
                            .await?;
                        None
                    }
                    BranchAction::Regenerate {
                        branch_id,
                        assistant,
                        input,
                    } => {
                        let (_, _, fresh) = self
                            .store
                            .regenerate(assistant, branch_id, input, revision)
                            .await?;
                        if fresh {
                            self.scheduler.enable(session_id);
                        }
                        None
                    }
                    BranchAction::Edit { branch_id, user } => {
                        let (_, draft) = self.store.edit(user, branch_id, revision).await?;
                        Some(draft)
                    }
                    BranchAction::Select { branch_id } => {
                        self.store
                            .select_branch(session_id, branch_id, revision)
                            .await?;
                        None
                    }
                };
                self.publish_session(session_id).await?;
                let snapshot = self.snapshot(Scope::Session { session_id }).await?;
                // Existing subscriptions receive an authoritative path replacement at the same boundary.
                for watcher in self.watchers.values() {
                    for (registration, (scope, _)) in &watcher.scopes {
                        if *scope == snapshot.scope {
                            let _ = watcher.send(Observed::Snapshot {
                                registration: *registration,
                                snapshot: snapshot.clone(),
                            });
                        }
                    }
                }
                Ok(BranchChange { snapshot, draft })
            }
            .await;
            let _ = pending.reply.send(result);
        }
        Ok(())
    }

    async fn stop(
        &mut self,
        root_id: SessionId,
        reply: Reply<()>,
    ) -> std::result::Result<(), (AshError, Reply<()>)> {
        match self.store.session(root_id).await {
            Ok(session) if session.parent_id.is_none() => {
                self.stop_scope(root_id, Some(reply));
                Ok(())
            }
            Ok(_) => Err((AppError::Forbidden.into(), reply)),
            Err(error) => Err((error, reply)),
        }
    }
    pub(crate) fn stop_scope(&mut self, id: SessionId, reply: Option<Reply<()>>) {
        self.stopping.entry(id).or_default().extend(reply);
        let affected = self
            .active
            .values()
            .filter(|v| v.session.id == id || v.session.root_id == id)
            .map(|v| v.session.id)
            .collect::<Vec<_>>();
        for target in affected {
            self.scheduler.pause(target);
            if let Some(active) = self.active.get(&target) {
                active.cancellation.cancel();
            }
        }
        // Remove pending targets in settle(), using the durable scope relationship.
    }
    async fn resume(&mut self, root_id: SessionId) -> Result<()> {
        let root = self.store.session(root_id).await?;
        if root.parent_id.is_some() {
            return Err(AppError::Forbidden.into());
        }
        if self.is_stopping(&root) {
            return Err(AppError::Busy.into());
        }
        for session in self.store.sessions(None, Some(root_id)).await? {
            if self.store.queued_count(session.id).await? > 0 {
                self.scheduler.enable(session.id);
                self.publish_session(session.id).await?;
            }
        }
        Ok(())
    }
    async fn start_compact(
        &mut self,
        session_id: SessionId,
        revision: u64,
        reply: Reply<()>,
    ) -> std::result::Result<(), (AshError, Reply<()>)> {
        let result = async {
            let session = self.store.session(session_id).await?;
            if session.revision != revision {
                return Err(AppError::Conflict.into());
            }
            if self.at_capacity()
                || self.active.contains_key(&session_id)
                || self.branch_pending.contains_key(&session_id)
                || self.is_stopping(&session)
                || self.store.queued_count(session_id).await? > 0
            {
                return Err(AppError::Busy.into());
            }
            let session = self.resolve_model(session).await?;
            let mut branch = self.store.branch(session.selected_branch_id).await?;
            let message = self.store.compact(session.selected_branch_id).await?;
            branch.head_message_id = Some(message.id);
            Ok((session, message, branch))
        }
        .await;
        match result {
            Ok((session, message, branch)) => {
                self.publish(
                    Change::MessageUpsert {
                        message: message.clone(),
                    },
                    Some(&session),
                );
                self.publish(Change::Branch { branch }, Some(&session));
                self.start(session, message, Some(reply)).await;
                if let Err(error) = self.publish_session(session_id).await {
                    tracing::error!(%error,"cannot publish compaction state");
                }
                Ok(())
            }
            Err(error) => Err((error, reply)),
        }
    }
    async fn set_model(
        &mut self,
        session_id: SessionId,
        model: String,
        expected: u64,
    ) -> Result<()> {
        if self.active.contains_key(&session_id)
            || self.branch_pending.contains_key(&session_id)
            || self
                .reservations
                .values()
                .any(|r| r.input.session_id == session_id)
        {
            return Err(AppError::Busy.into());
        }
        self.models
            .context_window(&model)
            .map_err(|e| AshError::Config(e.to_string()))?;
        let mut session = self.store.session(session_id).await?;
        session.config.model = ash_core::ModelId::new(model);
        self.store.update_session(session, expected).await?;
        self.publish_session(session_id).await
    }
    pub(crate) async fn delete_session(
        &mut self,
        id: SessionId,
        expected: u64,
        reply: DeleteReply,
    ) {
        let result = async {
            let session = self.store.session(id).await?;
            if session.revision != expected {
                return Err(AppError::Conflict.into());
            }
            if self.is_stopping(&session)
                || self
                    .store
                    .sessions(None, Some(session.root_id))
                    .await?
                    .iter()
                    .any(|s| self.deletions.contains_key(&s.id))
            {
                return Err(AppError::Busy.into());
            }
            Ok(())
        }
        .await;
        match result {
            Ok(()) => {
                self.deletions.insert(id, reply);
                self.stop_scope(id, None);
            }
            Err(error) => reply.send(Err(error)),
        }
    }
    async fn rename_session(&mut self, id: SessionId, title: String, expected: u64) -> Result<()> {
        let title = title.trim();
        if title.is_empty() {
            return Err(AshError::Config("session title must not be empty".into()));
        }
        if self.branch_pending.contains_key(&id) {
            return Err(AppError::Busy.into());
        }
        let mut session = self.store.session(id).await?;
        session.title = Some(title.to_owned());
        self.store.update_session(session, expected).await?;
        self.publish_session(id).await
    }
    async fn set_mark(
        &mut self,
        session_id: SessionId,
        mark: String,
        value: bool,
        expected: u64,
    ) -> Result<()> {
        if self.branch_pending.contains_key(&session_id) {
            return Err(AppError::Busy.into());
        }
        let mut session = self.store.session(session_id).await?;
        match mark.as_str() {
            "archived" => session.archived = value,
            _ => return Err(AshError::Config("unknown mark".into())),
        };
        self.store.update_session(session, expected).await?;
        self.publish_session(session_id).await
    }
    async fn save_models(&mut self, config: crate::ModelConfiguration) -> Result<()> {
        let path = self.resources.config.data_dir.join("model.yaml");
        let models =
            tokio::task::spawn_blocking(move || crate::settings::write_models(&path, config))
                .await
                .map_err(|error| AshError::Config(error.to_string()))?
                .map_err(|error| AshError::Config(error.to_string()))?;
        let selected = models
            .select(None, Some(&self.selected))
            .map_err(|error| AshError::Config(error.to_string()))?;
        self.models = Arc::new(models);
        self.set_default(selected).await
    }
    async fn set_default(&mut self, model: String) -> Result<()> {
        self.models
            .context_window(&model)
            .map_err(|e| AshError::Config(e.to_string()))?;
        self.store
            .set_preference("model".into(), model.clone())
            .await?;
        self.selected = model.clone();
        self.publish(Change::Preferences { model }, None);
        Ok(())
    }
    async fn settle(&mut self) -> Result<()> {
        // A pending regeneration can enable work; settle it while Stop still owns its barrier.
        self.settle_branches().await?;
        let barriers = self.stopping.keys().copied().collect::<Vec<_>>();
        for scope in barriers {
            let affected = self.store.sessions(None, Some(scope)).await?;
            let mut ids = affected.into_iter().map(|s| s.id).collect::<Vec<_>>();
            ids.push(scope);
            for id in &ids {
                self.scheduler.pause(*id);
            }
            if !ids.iter().any(|id| self.active.contains_key(id)) {
                if let Some(replies) = self.stopping.remove(&scope) {
                    for reply in replies {
                        let _ = reply.send(Ok(()));
                    }
                }
                if let Some(reply) = self.deletions.remove(&scope) {
                    let result = self.store.delete_session(scope).await;
                    match result {
                        Ok(deleted) => {
                            for session in deleted {
                                self.publish(
                                    Change::SessionDeleted {
                                        session_id: session.id,
                                    },
                                    Some(&session),
                                );
                            }
                            reply.send(Ok(()));
                        }
                        Err(error) => reply.send(Err(error)),
                    }
                } else {
                    for id in ids {
                        self.publish_session(id).await?;
                    }
                }
            }
        }
        self.settle_waits().await;
        self.publish_request_notifications().await?;
        let drains = std::mem::take(&mut self.drains);
        for (root, reply) in drains {
            if reply.is_closed() {
                continue;
            }
            let busy = self.active.values().any(|v| v.session.root_id == root)
                || self
                    .store
                    .sessions(None, Some(root))
                    .await?
                    .iter()
                    .any(|s| self.scheduler.is_enabled(&s.id));
            if busy {
                self.drains.push((root, reply));
            } else {
                let _ = reply.send(Ok(()));
            }
        }
        Ok(())
    }
    fn begin_shutdown(&mut self, reply: Option<Reply<()>>) {
        self.snapshot_shutdown.cancel();
        self.shutting_down = true;
        if reply.is_some() {
            self.shutdown_reply = reply;
        }
        self.scheduler.clear();
        for active in self.active.values() {
            active.cancellation.cancel();
        }
        for (_, pending) in self.branch_pending.drain() {
            let _ = pending.reply.send(Err(AppError::StorageUnavailable.into()));
        }
        for wait in self.waits.drain(..) {
            let _ = wait.reply.send(Err(AshError::Cancelled));
        }
    }
}

#[cfg(test)]
mod step_tests {
    use super::*;
    use ash_core::{SummaryProgress, ToolCallId, ToolProgress};

    #[test]
    fn tool_arguments_do_not_publish_steps_but_execution_phases_do() {
        let mut part = Part::new(PartBody::Tool {
            call_id: ToolCallId::new(),
            name: "wait_agent".into(),
            progress: ToolProgress::Preparing {
                input_text: "{".into(),
            },
        });
        for (progress, changed) in [
            (
                ToolProgress::Preparing {
                    input_text: "{}".into(),
                },
                false,
            ),
            (
                ToolProgress::Running {
                    input: serde_json::json!({}),
                },
                true,
            ),
            (
                ToolProgress::Finished {
                    input: serde_json::json!({}),
                    result: Ok(ToolOutput::default()),
                },
                true,
            ),
        ] {
            let previous = part.clone();
            if let PartBody::Tool {
                progress: current, ..
            } = &mut part.body
            {
                *current = progress;
            }
            assert_eq!(step_changed(Some(&previous), Some(&part)), changed);
        }
    }

    #[test]
    fn summary_completion_publishes_the_result_with_the_same_part_identity() {
        let part = Part::new(PartBody::Summary {
            progress: SummaryProgress::Running {
                started_at: "now".into(),
            },
        });
        let completed = Part {
            body: PartBody::Summary {
                progress: SummaryProgress::Finished {
                    text: "summary".into(),
                    covered_through: MessageId::new(),
                    elapsed_seconds: 1,
                },
            },
            ..part.clone()
        };
        assert!(step_changed(Some(&part), Some(&completed)));
    }

    #[test]
    fn reasoning_duration_and_text_do_not_publish_steps_but_rollback_does() {
        let part = Part::new(PartBody::Reasoning {
            text: "first".into(),
            elapsed_seconds: 0,
        });
        let updated = Part {
            body: PartBody::Reasoning {
                text: "first second".into(),
                elapsed_seconds: 2,
            },
            ..part.clone()
        };
        assert!(!step_changed(Some(&part), Some(&updated)));
        assert!(step_changed(Some(&updated), None));
        assert!(!step_changed(None, None));
    }
}
