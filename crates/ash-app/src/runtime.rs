use crate::{
    context,
    domain::{BranchAction, BranchPreparation},
    observation::{Observed, ReadRange, Watcher},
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
    MessageKind, MessageResult, MessageState, Part, PartBody, PartId, ProjectId, SessionId,
    ToolContext, ToolOutput, Usage,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::PathBuf,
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
    Bot(Box<crate::bots::BotCommand>),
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
    ReorderProject {
        id: ProjectId,
        before_project_id: Option<ProjectId>,
        reply: Reply<()>,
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
    DebugMessages {
        session_id: SessionId,
        branch_id: Option<BranchId>,
        before: Option<MessageId>,
        reply: Reply<crate::DebugPage>,
    },
    ConfirmedText {
        id: MessageId,
        part_ids: Vec<PartId>,
        reply: Reply<Vec<(PartId, String)>>,
    },
    PublicMessage {
        session_id: SessionId,
        message_id: MessageId,
        reply: Reply<Arc<crate::MessageView>>,
    },
    ToolInput {
        session_id: SessionId,
        message_id: MessageId,
        part_id: PartId,
        reply: Reply<crate::ToolInputResponse>,
    },
    ToolResult {
        session_id: SessionId,
        message_id: MessageId,
        part_id: PartId,
        reply: Reply<crate::ToolResultResponse>,
    },
    Attachment {
        session_id: SessionId,
        message_id: MessageId,
        part_id: PartId,
        position: u32,
        reply: Reply<crate::Attachment>,
    },
    Inputs {
        session_id: SessionId,
        input_ids: Vec<MessageId>,
        reply: Reply<Vec<Arc<crate::MessageView>>>,
    },
    Send {
        branch_id: BranchId,
        message_id: MessageId,
        input: Input,
        in_reply_to: Option<MessageId>,
        mode: ash_core::InputMode,
        reply: Reply<()>,
    },
    PromoteInput {
        branch_id: BranchId,
        message_id: MessageId,
        execution_id: MessageId,
        reply: Reply<()>,
    },
    ReadSession {
        id: SessionId,
        reply: Reply<Snapshot>,
    },
    ExportHistory {
        session_id: SessionId,
        reply: Reply<Vec<Arc<Message>>>,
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
    SetArchived {
        session_id: SessionId,
        value: bool,
        expected_revision: u64,
        reply: Reply<()>,
    },
    SaveModels {
        config: crate::ModelConfiguration,
        reply: Reply<()>,
    },
    SaveExtensions {
        config: crate::ExtensionConfiguration,
        reply: Reply<()>,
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
    ModelDefaults {
        reply: Reply<crate::ModelDefaults>,
    },
    ChildDefaultModel {
        model: Option<String>,
        reply: Reply<()>,
    },
    Observer {
        reply: Reply<Observer>,
    },
    Subscribe {
        observer: u64,
        registration: u64,
        scope: Scope,
        history_limit: crate::HistoryLimit,
        reply: Reply<()>,
    },
    Read {
        observer: u64,
        registration: u64,
        request_id: String,
        request: crate::ReadRequest,
        reply: Reply<()>,
    },
    CancelRead {
        observer: u64,
        registration: u64,
        request_id: String,
        reply: Reply<()>,
    },
    ReleaseRange {
        observer: u64,
        registration: u64,
        range_id: String,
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
    Collaboration(crate::operations::HostCommand),
    InterruptAgent {
        context: ToolContext,
        target: SessionId,
        reply: Reply<()>,
    },
    Tool {
        context: ToolContext,
        kind: crate::collaboration::ToolKind,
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
            Self::Collaboration(command) => command.reject(),
            Self::Bot(command) => command.reject(),
            Self::Projects { reply } => {
                reject!(reply)
            }
            Self::RegisterProject { reply, .. } | Self::UpdateProject { reply, .. } => {
                reject!(reply)
            }
            Self::ReorderProject { reply, .. } => {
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
            Self::DebugMessages { reply, .. } => {
                reject!(reply)
            }
            Self::ConfirmedText { reply, .. } => {
                reject!(reply)
            }
            Self::PublicMessage { reply, .. } => {
                reject!(reply)
            }
            Self::ToolInput { reply, .. } => {
                reject!(reply)
            }
            Self::ToolResult { reply, .. } => {
                reject!(reply)
            }
            Self::Attachment { reply, .. } => {
                reject!(reply)
            }
            Self::Branch { reply, .. } => {
                reject!(reply)
            }
            Self::ReadSession { reply, .. } => {
                reject!(reply)
            }
            Self::ExportHistory { reply, .. } => {
                reject!(reply)
            }
            Self::ModelDefaults { reply } => {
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
            Self::Inputs { reply, .. } => {
                reject!(reply)
            }
            Self::CreateSession { reply, .. }
            | Self::Send { reply, .. }
            | Self::PromoteInput { reply, .. }
            | Self::Withdraw { reply, .. }
            | Self::CopySession { reply, .. }
            | Self::Cancel { reply, .. }
            | Self::Stop { reply, .. }
            | Self::InterruptAgent { reply, .. }
            | Self::Resume { reply, .. }
            | Self::Compact { reply, .. }
            | Self::SetModel { reply, .. }
            | Self::DeleteSession { reply, .. }
            | Self::RenameSession { reply, .. }
            | Self::SetArchived { reply, .. }
            | Self::DefaultModel { reply, .. }
            | Self::ChildDefaultModel { reply, .. }
            | Self::SaveModels { reply, .. }
            | Self::SaveExtensions { reply, .. }
            | Self::RefreshSkills { reply }
            | Self::Subscribe { reply, .. }
            | Self::Read { reply, .. }
            | Self::CancelRead { reply, .. }
            | Self::ReleaseRange { reply, .. }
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
    context: engine::ExecutionContext,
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
    async fn agent(
        &self,
        session: Session,
        project: Project,
        models: &Models,
        bot: bool,
    ) -> Result<Agent> {
        models
            .prepare(session.config.model.as_str())
            .map_err(|error| AshError::Config(error.into()))?;
        let limit = models
            .context_window(session.config.model.as_str())
            .map_err(|error| AshError::Config(error.into()))?;
        let extensions: Vec<Arc<dyn ash_core::Extension>> = vec![
            self.instructions.clone(),
            Arc::new(self.skills.with_profile(session.config.profile.as_ref())),
            Arc::new(self.mcp.with_profile(session.config.profile.as_ref())),
            Arc::new(crate::collaboration::Collaboration::new(
                self.sender.clone(),
                self.bytes.clone(),
                &session,
                bot,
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
        .map_err(|error| AshError::Config(error.into()))?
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
        let bot = store.bot_enabled(session.id).await?.is_some();
        let agent = self.agent(session, project, models, bot).await?;
        let protocol = models
            .continuation_protocol(&route)
            .map_err(|e| AshError::Config(e.into()))?;
        let model = models
            .api_model(&route)
            .map_err(|e| AshError::Config(e.into()))?;
        let context = context::load(
            store,
            message.branch_id,
            (message.kind() == MessageKind::Normal).then_some(message.id),
            &route,
            protocol,
            &model,
            models
                .input_budget(&route)
                .map_err(|error| AshError::Config(error.into()))?,
        )
        .await?;
        Ok(PreparedExecution { agent, context })
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Receiving {
    Open,
    Closing,
}

pub(crate) struct ActiveExecution {
    pub message: Message,
    pub temporary_parts: crate::active_parts::ActiveParts,
    pub live_usage: Usage,
    pub session: Session,
    pub cancellation: CancellationToken,
    pub task_id: tokio::task::Id,
    pub compact_reply: Option<Reply<()>>,
    pub reservations: HashMap<MessageId, Reservation>,
    user_inputs: HashSet<MessageId>,
    receiving: Receiving,
    staged: Option<Arc<[Part]>>,
}
impl ActiveExecution {
    fn part(&self, id: PartId) -> Option<(&Part, crate::PartDurability)> {
        self.temporary_parts
            .parts
            .iter()
            .map(|part| (part, crate::PartDurability::Temporary))
            .chain(
                self.message
                    .parts
                    .iter()
                    .map(|part| (part, crate::PartDurability::Confirmed)),
            )
            .find(|(part, _)| part.id == id)
    }
    fn tool(&self, id: PartId) -> Result<(&ash_core::ToolProgress, crate::PartDurability)> {
        match self.part(id) {
            Some((
                Part {
                    body: PartBody::Tool { progress, .. },
                    ..
                },
                durability,
            )) => Ok((progress, durability)),
            Some(_) => Err(AppError::Conflict.into()),
            None => Err(AppError::NotFound.into()),
        }
    }
    fn current_step(&self) -> Option<crate::StepPreview> {
        self.temporary_parts
            .parts
            .iter()
            .rev()
            .chain(self.message.parts.iter().rev())
            .find_map(crate::StepPreview::from_part)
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

/// An input reserved by the ActiveExecution that owns this record.
pub(crate) struct Reservation {
    pub part_id: PartId,
    pub input: Arc<Message>,
}
struct BranchPending {
    action: BranchAction,
    reply: Reply<BranchChange>,
}
struct PendingRead {
    observer: u64,
    registration: u64,
    request_id: String,
    request: crate::ReadRequest,
}
pub(crate) struct DeleteReply(pub Reply<()>);
impl DeleteReply {
    fn send(self, result: Result<()>) {
        let _ = self.0.send(result);
    }
}
/// Keeps eligibility, fair iteration and wakeups in sync.
#[derive(Clone, Copy)]
enum ScheduleState {
    Ready(storage::StartPermission),
    Paused,
}
#[derive(Default)]
pub(crate) struct Scheduler {
    states: BTreeMap<SessionId, ScheduleState>,
    order: VecDeque<SessionId>,
    pending: bool,
}
impl Scheduler {
    pub(crate) fn enable(&mut self, id: SessionId) {
        let permission = match self.states.get(&id) {
            Some(ScheduleState::Ready(permission)) => *permission,
            _ => storage::StartPermission::Queued,
        };
        self.authorize(id, permission);
    }
    fn authorize(&mut self, id: SessionId, permission: storage::StartPermission) {
        if !self.is_enabled(&id) {
            self.order.push_back(id);
        }
        self.states.insert(id, ScheduleState::Ready(permission));
        self.wake();
    }
    fn permission(&self, id: SessionId) -> Option<storage::StartPermission> {
        match self.states.get(&id) {
            Some(ScheduleState::Ready(permission)) => Some(*permission),
            _ => None,
        }
    }
    fn started(&mut self, id: SessionId) {
        if let Some(ScheduleState::Ready(permission)) = self.states.get_mut(&id) {
            *permission = storage::StartPermission::Queued;
        }
    }
    fn pause(&mut self, id: SessionId) {
        self.disable(id);
        self.states.insert(id, ScheduleState::Paused);
    }
    fn disable(&mut self, id: SessionId) {
        self.states.remove(&id);
        self.order.retain(|v| *v != id);
    }
    pub(crate) fn is_enabled(&self, id: &SessionId) -> bool {
        matches!(self.states.get(id), Some(ScheduleState::Ready(_)))
    }
    pub(crate) fn is_paused(&self, id: &SessionId) -> bool {
        matches!(self.states.get(id), Some(ScheduleState::Paused))
    }
    pub(crate) fn wake(&mut self) {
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
        self.states.clear();
        self.order.clear();
        self.pending = false;
    }
}

pub(crate) struct Runtime {
    pub store: Store,
    pub resources: Arc<Resources>,
    pub selected: String,
    pub(crate) models: Arc<Models>,
    pub active: HashMap<SessionId, ActiveExecution>,
    pub(crate) scheduler: Scheduler,
    pub stopping: HashMap<SessionId, Vec<Reply<()>>>,
    pub host_waits: Vec<crate::waiting::HostWait>,
    pub agent_waits: Vec<crate::waiting::AgentWait>,
    drains: Vec<(SessionId, Reply<()>)>,
    deletions: HashMap<SessionId, DeleteReply>,
    watchers: HashMap<u64, Watcher>,
    reads: VecDeque<PendingRead>,
    next_observer: u64,
    tasks: JoinSet<engine::ExecutionOutcome>,
    events: engine::Sender,
    event_receiver: engine::Receiver,
    dirty_messages: HashSet<MessageId>,
    next_message_update: Option<Instant>,
    branch_pending: HashMap<SessionId, BranchPending>,
    limits: engine::Limits,
    shutting_down: bool,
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
        let (events, event_receiver) = engine::channel(64);
        Self {
            store,
            resources,
            selected,
            models,
            active: HashMap::new(),
            scheduler: Scheduler::default(),
            stopping: HashMap::new(),
            host_waits: Vec::new(),
            agent_waits: Vec::new(),
            drains: Vec::new(),
            deletions: HashMap::new(),
            watchers: HashMap::new(),
            reads: VecDeque::new(),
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
            let deadline = self
                .next_message_update
                .into_iter()
                .chain(self.agent_waits.iter().map(|wait| wait.deadline))
                .chain(self.host_waits.iter().map(|wait| wait.deadline))
                .min();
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
                _ = std::future::ready(()), if !self.reads.is_empty() && !self.shutting_down => {
                    if let Some(read) = self.reads.pop_front() {
                        if let Err(error) = self.read(read.observer, read.registration, read.request_id, read.request).await {
                            if let Some(watcher) = self.watchers.remove(&read.observer) {
                                watcher.close(match error { AshError::App(kind) => kind, _ => AppError::StorageUnavailable });
                            }
                        }
                    }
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
        match command {
            Command::Collaboration(command) => command.handle(self).await,
            Command::Bot(command) => command.handle(self).await?,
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
            Command::ReorderProject {
                id,
                before_project_id,
                reply,
            } => {
                let _ = reply.send(self.store.reorder_project(id, before_project_id).await);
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
                let result = self.create_session(id, project_id, profile, model).await;
                let _ = reply.send(result);
            }
            Command::Session { id, reply } => {
                let _ = reply.send(self.view(id).await);
            }
            Command::Message { id, reply } => {
                let _ = reply.send(self.store.message(id).await);
            }
            Command::DebugMessages {
                session_id,
                branch_id,
                before,
                reply,
            } => {
                let _ = reply.send(
                    self.store
                        .debug_messages(session_id, branch_id, before)
                        .await,
                );
            }
            Command::ConfirmedText {
                id,
                part_ids,
                reply,
            } => {
                let _ = reply.send(self.store.confirmed_text(id, part_ids).await);
            }
            Command::PublicMessage {
                session_id,
                message_id,
                reply,
            } => {
                let result = if let Some(active) = self
                    .active
                    .get(&session_id)
                    .filter(|active| active.message.id == message_id)
                {
                    Self::active_view(active)
                } else {
                    self.store.public_message(session_id, message_id).await
                };
                let _ = reply.send(result);
            }
            Command::ToolInput {
                session_id,
                message_id,
                part_id,
                reply,
            } => {
                let result = if let Some(active) = self
                    .active
                    .get(&session_id)
                    .filter(|a| a.message.id == message_id)
                {
                    active.tool(part_id).and_then(|(progress, durability)| {
                        if progress.input_byte_len() > crate::MESSAGE_BYTES {
                            return Err(AppError::PayloadTooLarge.into());
                        }
                        match progress {
                            ash_core::ToolProgress::Preparing { .. } => {
                                Ok(crate::ToolInputResponse::NotReady)
                            }
                            ash_core::ToolProgress::Running { input }
                            | ash_core::ToolProgress::Finished { input, .. } => {
                                Ok(crate::ToolInputResponse::Available {
                                    part_id,
                                    durability,
                                    content: input.clone(),
                                })
                            }
                        }
                    })
                } else {
                    self.store
                        .tool_input(session_id, message_id, part_id)
                        .await
                        .map(|content| crate::ToolInputResponse::Available {
                            part_id,
                            durability: crate::PartDurability::Confirmed,
                            content,
                        })
                };
                let _ = reply.send(result);
            }
            Command::ToolResult {
                session_id,
                message_id,
                part_id,
                reply,
            } => {
                let result = if let Some(active) = self
                    .active
                    .get(&session_id)
                    .filter(|active| active.message.id == message_id)
                {
                    active
                        .tool(part_id)
                        .and_then(|(progress, durability)| match progress {
                            ash_core::ToolProgress::Finished { result, .. } => {
                                crate::tool_result::check_size(result)?;
                                Ok(crate::ToolResultResponse::Available {
                                    part_id,
                                    durability,
                                    content: Arc::new(result.clone()),
                                })
                            }
                            _ => Ok(crate::ToolResultResponse::NotReady),
                        })
                } else {
                    self.store
                        .tool_result(session_id, message_id, part_id)
                        .await
                };
                let _ = reply.send(result);
            }
            Command::Attachment {
                session_id,
                message_id,
                part_id,
                position,
                reply,
            } => {
                let result = if let Some(active) = self
                    .active
                    .get(&session_id)
                    .filter(|active| active.message.id == message_id)
                {
                    active
                        .part(part_id)
                        .and_then(|(part, _)| {
                            crate::read_model::images(&part.body).nth(position as usize)
                        })
                        .ok_or(AppError::NotFound)
                        .and_then(|(media_type, data)| {
                            if data.len() > 16 * 1024 * 1024 {
                                return Err(AppError::PayloadTooLarge);
                            }
                            Ok(crate::Attachment {
                                media_type: media_type.to_owned(),
                                data: data.clone(),
                            })
                        })
                        .map_err(Into::into)
                } else {
                    self.store
                        .attachment(session_id, message_id, part_id, position)
                        .await
                };
                let _ = reply.send(result);
            }
            Command::ReadSession { id, reply } => {
                let _ = reply.send(self.snapshot(Scope::Session { session_id: id }).await);
            }
            Command::ExportHistory { session_id, reply } => {
                let result = async {
                    let session = self.store.session(session_id).await?;
                    self.store.history(session.selected_branch_id).await
                }
                .await;
                let _ = reply.send(result);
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
            Command::Inputs {
                session_id,
                input_ids,
                reply,
            } => {
                let result = self.store.public_inputs(session_id, input_ids).await;
                let _ = reply.send(result);
            }
            Command::Send {
                branch_id,
                message_id,
                input,
                in_reply_to,
                mode,
                reply,
            } => {
                let result = self
                    .send_user_input(branch_id, message_id, input, in_reply_to, mode)
                    .await;
                let _ = reply.send(result);
            }
            Command::PromoteInput {
                branch_id,
                message_id,
                execution_id,
                reply,
            } => {
                let result = self
                    .promote_input(branch_id, message_id, execution_id)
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
                self.delete_session(session_id, expected_revision, DeleteReply(reply))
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
            Command::SetArchived {
                session_id,
                value,
                expected_revision,
                reply,
            } => {
                let result = self
                    .set_archived(session_id, value, expected_revision)
                    .await;
                let _ = reply.send(result);
            }
            Command::SaveModels { config, reply } => {
                let result = self.save_models(config).await;
                let _ = reply.send(result);
            }

            Command::SaveExtensions { config, reply } => {
                let result = self.save_extensions(config).await;
                let _ = reply.send(result);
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
            Command::ModelDefaults { reply } => {
                let result = self
                    .store
                    .preference("child_model".into())
                    .await
                    .map(|child_model| crate::ModelDefaults {
                        model: self.selected.clone(),
                        child_model,
                    });
                let _ = reply.send(result);
            }
            Command::ChildDefaultModel { model, reply } => {
                let result = self.set_child_default(model).await;
                let _ = reply.send(result);
            }
            Command::DefaultModel { model, reply } => {
                let result = self.set_default(model).await;
                let _ = reply.send(result);
            }
            Command::Observer { reply } => {
                self.next_observer += 1;
                let id = self.next_observer;
                let (watcher, receiver, closed) = Watcher::new();
                self.watchers.insert(id, watcher);
                let _ = reply.send(Ok(Observer {
                    id,
                    receiver,
                    closed,
                    closed_seen: false,
                }));
            }
            Command::Subscribe {
                observer,
                registration,
                scope,
                history_limit,
                reply,
            } => {
                let result = self
                    .subscribe(observer, registration, scope, history_limit)
                    .await;
                let _ = reply.send(result);
            }
            Command::Read {
                observer,
                registration,
                request_id,
                request,
                reply,
            } => {
                let result = self.queue_read(PendingRead {
                    observer,
                    registration,
                    request_id,
                    request,
                });
                let _ = reply.send(result);
            }
            Command::CancelRead {
                observer,
                registration,
                request_id,
                reply,
            } => {
                let result = if let Some(index) = self.reads.iter().position(|read| {
                    read.observer == observer
                        && read.registration == registration
                        && read.request_id == request_id
                }) {
                    self.reads.remove(index);
                    self.watchers
                        .get(&observer)
                        .ok_or(AppError::NotFound)
                        .map_err(Into::into)
                        .and_then(|watcher| {
                            watcher.send(Observed::Page {
                                registration,
                                request_id,
                                page: crate::ReadPage::Error {
                                    error: crate::ReadError {
                                        kind: AppError::ReadCancelled,
                                        message: AppError::ReadCancelled.to_string(),
                                    },
                                },
                                budget: None,
                            })
                        })
                } else {
                    Ok(())
                };
                let _ = reply.send(result);
            }
            Command::ReleaseRange {
                observer,
                registration,
                range_id,
                reply,
            } => {
                if let Some(ranges) = self
                    .watchers
                    .get_mut(&observer)
                    .and_then(|watcher| watcher.ranges.get_mut(&registration))
                {
                    ranges.remove(&range_id);
                }
                self.prune_observer(observer);
                let _ = reply.send(Ok(()));
            }
            Command::Unsubscribe {
                observer,
                registration,
                reply,
            } => {
                self.reads
                    .retain(|read| read.observer != observer || read.registration != registration);
                if let Some(watcher) = self.watchers.get_mut(&observer) {
                    watcher.scopes.remove(&registration);
                    watcher.ranges.remove(&registration);
                }
                self.prune_observer(observer);
                let _ = reply.send(Ok(()));
            }
            Command::ReleaseObserver { observer, reply } => {
                self.reads.retain(|read| read.observer != observer);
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
                kind,
                args,
                reply,
            } => self.tool(context, kind, args, reply).await,
            Command::InterruptAgent {
                context,
                target,
                reply,
            } => {
                let authorized = self
                    .authorize_interrupt(&crate::operations::Invocation::Tool(context), target)
                    .await;
                match authorized {
                    Ok(()) => self.stop_scope(target, Some(reply)),
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
        }
        Ok(())
    }
    pub async fn view(&self, id: SessionId) -> Result<SessionView> {
        let session = self.store.session(id).await?;
        let active = self.active.get(&id);
        let active_message_id = active.map(|v| v.message.id);
        let active_started_at =
            active
                .and_then(|v| v.message.execution())
                .map(|execution| match execution {
                    ash_core::MessageExecution::Running { started_at, .. }
                    | ash_core::MessageExecution::Finished { started_at, .. } => started_at.clone(),
                });
        let stopping = self.is_stopping(&session);
        let current_step = match active {
            Some(active) => active.current_step(),
            None => self.store.head_preview(id).await?,
        };
        Ok(SessionView {
            session,
            active_message_id,
            active_started_at,
            last_result: self.store.last_result(id).await?,
            queued: self.store.queued_count(id).await?,
            dispatch_enabled: self.scheduler.is_enabled(&id),
            bot_enabled: self.store.bot_enabled(id).await?,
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
        profile: Option<String>,
        model: Option<String>,
    ) -> Result<()> {
        let session = self
            .new_session(id, project_id, None, "root".into(), profile, model)
            .await?;
        self.store.create_session(session).await?;
        self.publish_session(id).await
    }
    pub(crate) async fn new_session(
        &self,
        id: SessionId,
        project_id: ProjectId,
        parent: Option<SessionId>,
        name: String,
        profile: Option<String>,
        model: Option<String>,
    ) -> Result<Session> {
        let default = if parent.is_some() && model.is_none() {
            self.store
                .preference("child_model".into())
                .await?
                .filter(|model| self.models.context_window(model).is_ok())
        } else {
            None
        };
        let config = AgentConfig::new(
            ash_core::ModelId::new(model.or(default).unwrap_or_else(|| self.selected.clone())),
            Some(Profile::builtin(
                profile.as_deref().unwrap_or(&self.resources.config.profile),
            )?),
            Some(BASE_INSTRUCTIONS.into()),
        );
        self.models
            .context_window(config.model.as_str())
            .map_err(|e| AshError::Config(e.into()))?;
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
            name,
            title: None,
            config,
            archived: false,
            revision: 0,
            origin: None,
            updated_at: created_at.clone(),
            created_at,
        })
    }
    async fn send_user_input(
        &mut self,
        branch_id: BranchId,
        message_id: MessageId,
        input: Input,
        in_reply_to: Option<MessageId>,
        mode: ash_core::InputMode,
    ) -> Result<()> {
        input.validate()?;
        let branch = self.store.branch(branch_id).await?;
        let session = self.store.session(branch.session_id).await?;
        let reply_to = if let Some(id) = in_reply_to {
            Some(self.store.message(id).await?.reference(None))
        } else {
            None
        };
        if self.is_stopping(&session) && !self.store.message_exists(message_id).await? {
            return Err(AppError::Busy.into());
        }
        let (message, fresh) = self
            .store
            .send_mode(branch_id, message_id, input, None, reply_to, mode)
            .await?;
        if fresh {
            if mode != ash_core::InputMode::Inject {
                self.scheduler.enable(session.id);
            }
            self.publish(
                Change::MessageBaseline {
                    range_id: uuid::Uuid::new_v4().to_string(),
                    message: Arc::new(crate::MessageView::new(&message)),
                },
                Some(&session),
            );
            self.publish_session(session.id).await?;
        }
        Ok(())
    }
    async fn promote_input(
        &mut self,
        branch_id: BranchId,
        message_id: MessageId,
        execution_id: MessageId,
    ) -> Result<()> {
        let branch = self.store.branch(branch_id).await?;
        let active = self
            .active
            .get(&branch.session_id)
            .ok_or(AppError::Conflict)?;
        if active.message.id != execution_id
            || active.receiving != Receiving::Open
            || active.cancellation.is_cancelled()
            || self.is_stopping(&active.session)
            || active.reservations.contains_key(&message_id)
        {
            return Err(AppError::Conflict.into());
        }
        let session = active.session.clone();
        let storage::InputPromotion::Changed(message) = self
            .store
            .promote_input(branch_id, message_id, execution_id)
            .await?
        else {
            return Ok(());
        };
        self.publish(
            Change::MessageBaseline {
                range_id: uuid::Uuid::new_v4().to_string(),
                message: Arc::new(crate::MessageView::new(&message)),
            },
            Some(&session),
        );
        self.publish_session(session.id).await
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
        let desired = if self.store.bot_enabled(session.id).await?.is_some() {
            self.store
                .bot_model_override(session.id)
                .await?
                .unwrap_or_else(|| self.selected.clone())
        } else {
            session.config.model.as_str().to_owned()
        };
        let resolved = if self.models.context_window(&desired).is_ok() {
            desired
        } else {
            self.selected.clone()
        };
        if session.config.model.as_str() != resolved {
            session.config.model = ash_core::ModelId::new(resolved);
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
            .agent_waits
            .iter()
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
            if self.is_stopping(&session) || self.store.bot_enabled(id).await? == Some(false) {
                self.scheduler.pause(id);
                continue;
            }
            let session = self.resolve_model(session).await?;
            let Some((input, message)) = self
                .store
                .claim_authorized(
                    session.selected_branch_id,
                    self.scheduler.permission(id).ok_or(AppError::Conflict)?,
                )
                .await?
            else {
                if !self
                    .store
                    .startable_input_pending(session.selected_branch_id)
                    .await?
                {
                    self.scheduler.disable(id);
                    self.publish_session(id).await?;
                    self.settle_pending = true;
                }
                continue;
            };
            self.scheduler.started(id);
            // The claim transaction is already durable. This pause exists only so a
            // fault-injection subprocess can be killed before the turn task is spawned.
            Self::pause_after_claim().await;
            self.start(session.clone(), message.clone(), None).await;
            self.publish(
                Change::MessageBaseline {
                    range_id: uuid::Uuid::new_v4().to_string(),
                    message: Arc::new(crate::MessageView::new(&input)),
                },
                Some(&session),
            );
            self.publish(
                Change::MessageBaseline {
                    range_id: uuid::Uuid::new_v4().to_string(),
                    message: Arc::new(crate::MessageView::new(&message)),
                },
                Some(&session),
            );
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
            match setup {
                Ok(PreparedExecution { agent, context }) if !cancel.is_cancelled() => {
                    engine::run(
                        models,
                        agent,
                        context,
                        engine::Execution {
                            session_id: running.session_id,
                            kind: running.kind(),
                            committer,
                            events: Events::new(running.id, route, events).with_inbox(),
                            cancellation: cancel,
                            limits,
                        },
                    )
                    .await
                }
                Ok(_) | Err(AshError::Cancelled) => {
                    committer.finish(MessageResult::Cancelled, Usage::default())
                }
                Err(error) => {
                    committer.finish(MessageResult::Failed(error.to_string()), Usage::default())
                }
            }
        });
        self.active.insert(
            session.id,
            ActiveExecution {
                live_usage: message.usage(),
                message: message.as_ref().clone(),
                temporary_parts: crate::active_parts::ActiveParts::default(),
                session,
                cancellation,
                task_id: handle.id(),
                compact_reply,
                reservations: HashMap::new(),
                user_inputs: HashSet::new(),
                receiving: Receiving::Open,
                staged: None,
            },
        );
    }
    fn close_inbox(&mut self, message_id: MessageId) -> Result<()> {
        let active = self
            .active
            .values_mut()
            .find(|active| active.message.id == message_id)
            .ok_or(AppError::Conflict)?;
        active.receiving = Receiving::Closing;
        Ok(())
    }
    async fn receive_inputs(
        &mut self,
        message_id: MessageId,
    ) -> Result<Option<engine::InputBatch>> {
        let active = self
            .active
            .values()
            .find(|a| a.message.id == message_id)
            .ok_or(AppError::Conflict)?;
        if active.receiving != Receiving::Open
            || active.cancellation.is_cancelled()
            || self.is_stopping(&active.session)
            || !active.reservations.is_empty()
        {
            return Err(AppError::Conflict.into());
        }
        let session_id = active.session.id;
        let messages = self.store.inbox(active.message.branch_id).await?;
        let active = self.active.get_mut(&session_id).ok_or(AppError::Conflict)?;
        active.user_inputs.extend(
            messages
                .iter()
                .filter(|message| message.origin() == Some(&ash_core::InputOrigin::User))
                .map(|message| message.id),
        );
        if messages.is_empty() {
            return Ok(None);
        }
        let part_id = PartId::new();
        let inputs = messages
            .into_iter()
            .map(|message| {
                let input = engine::InboxInput {
                    id: message.id,
                    content: Arc::new(message.model_input()),
                };
                active.reservations.insert(
                    message.id,
                    Reservation {
                        part_id,
                        input: message,
                    },
                );
                input
            })
            .collect();
        Ok(Some(engine::InputBatch { part_id, inputs }))
    }
    async fn engine_event(&mut self, event: EngineEvent) -> Result<()> {
        let observed = |id: MessageId| {
            self.watchers
                .values()
                .any(|watcher| watcher.active.contains(&id))
        };
        let message_id = match &event {
            EngineEvent::Commit(request) => request.message_id,
            EngineEvent::Inbox { message_id, .. }
            | EngineEvent::CloseInbox { message_id, .. }
            | EngineEvent::Stage { message_id, .. }
            | EngineEvent::Inspect { message_id, .. }
            | EngineEvent::Change { message_id, .. }
            | EngineEvent::Tool { message_id, .. } => *message_id,
        };
        let observed = observed(message_id);
        let changed_session = match event {
            EngineEvent::Inbox { message_id, reply } => {
                let result = self.receive_inputs(message_id).await;
                let _ = reply.send(result);
                return Ok(());
            }
            EngineEvent::CloseInbox { message_id, reply } => {
                let _ = reply.send(self.close_inbox(message_id));
                return Ok(());
            }
            EngineEvent::Commit(request) => return self.commit(request).await,
            EngineEvent::Stage { message_id, parts } => {
                let active = self
                    .active
                    .values_mut()
                    .find(|active| active.message.id == message_id)
                    .ok_or(AppError::Conflict)?;
                if parts.iter().any(|part| {
                    active
                        .message
                        .parts
                        .iter()
                        .any(|confirmed| confirmed.id == part.id)
                }) {
                    return Err(AppError::Conflict.into());
                }
                active.temporary_parts.stage(&parts, observed)?;
                active.staged = Some(parts);
                self.dirty_messages.insert(message_id);
                None
            }
            EngineEvent::Inspect { message_id, reply } => {
                let result = self
                    .active
                    .values()
                    .find(|active| active.message.id == message_id)
                    .map(|active| active.temporary_parts.parts.clone())
                    .ok_or_else(|| AppError::NotFound.into());
                let _ = reply.send(result);
                return Ok(());
            }
            EngineEvent::Change {
                message_id,
                changes,
                usage,
            } => {
                let Some(active) = self
                    .active
                    .values_mut()
                    .find(|a| a.message.id == message_id)
                else {
                    return Ok(());
                };
                let old = active.current_step();
                for change in changes {
                    active.temporary_parts.apply(change, observed)?;
                }
                active.live_usage = usage;
                let current = active.current_step();
                let changed = activity_changed(old.as_ref(), current.as_ref());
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
                let old = active.current_step();
                active.temporary_parts.put(*part, observed)?;
                let current = active.current_step();
                let changed = activity_changed(old.as_ref(), current.as_ref());
                self.dirty_messages.insert(message_id);
                changed.then_some(active.session.id)
            }
        };
        if self
            .active
            .values()
            .any(|active| active.temporary_parts.pending_bytes >= 64 * 1024)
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
        let Some(session) = self
            .active
            .values()
            .find(|a| a.message.id == request.message_id)
            .map(|a| a.session.clone())
        else {
            let _ = request.reply.send(Err(AppError::Conflict.into()));
            return Ok(());
        };
        let part_ids: HashSet<_> = request.part_ids.iter().copied().collect();
        let parts = self
            .active
            .get_mut(&session.id)
            .and_then(|active| active.staged.take());
        let Some(parts) = parts else {
            let _ = request.reply.send(Err(AppError::Conflict.into()));
            return Ok(());
        };
        let valid = part_ids.len() == request.part_ids.len()
            && parts
                .iter()
                .map(|part| part.id)
                .eq(request.part_ids.iter().copied())
            && self
                .active
                .get(&session.id)
                .is_some_and(|active| request.usage.covers(active.live_usage));
        if !valid {
            let _ = request.reply.send(Err(AppError::Conflict.into()));
            return Ok(());
        }
        let consumed = parts
            .iter()
            .flat_map(|part| match &part.body {
                PartBody::Received { input_ids } => input_ids
                    .iter()
                    .map(|id| (*id, part.id))
                    .collect::<Vec<_>>(),
                _ => Vec::new(),
            })
            .collect::<Vec<_>>();
        if (!consumed.is_empty() && consumed.len() != self.active[&session.id].reservations.len())
            || consumed.iter().any(|(id, part)| {
                self.active[&session.id]
                    .reservations
                    .get(id)
                    .is_none_or(|r| r.part_id != *part)
            })
        {
            let _ = request.reply.send(Err(AppError::Conflict.into()));
            return Ok(());
        }
        let mut candidate = self.active[&session.id].message.clone();
        if let Err(error) = candidate.confirm(parts.as_ref().to_vec(), request.usage) {
            let _ = request.reply.send(Err(error));
            return Ok(());
        }
        let mut received_inputs = Vec::new();
        for (id, part) in &consumed {
            let mut input = self.active[&session.id].reservations[id]
                .input
                .as_ref()
                .clone();
            if let Err(error) = input.consume(candidate.part_reference(*part)) {
                let _ = request.reply.send(Err(error));
                return Ok(());
            }
            received_inputs.push(input);
        }
        self.flush_messages();
        match self
            .store
            .confirm(request.message_id, parts, request.usage, consumed.clone())
            .await
        {
            Ok(parts) => {
                if let Some(active) = self.active.get_mut(&session.id) {
                    active
                        .reservations
                        .retain(|_, reservation| !part_ids.contains(&reservation.part_id));
                    active.message = candidate;
                    active.temporary_parts.discard_confirmed();
                    active.live_usage = request.usage;
                }
                let visible = parts
                    .iter()
                    .filter(|part| !part.body.is_internal())
                    .map(|part| part.id)
                    .collect();
                self.publish(
                    Change::MessageUpdate {
                        update: crate::MessageUpdate {
                            session_id: session.id,
                            message_id: request.message_id,
                            state: self
                                .active
                                .get(&session.id)
                                .map(|active| active.message.state.clone()),
                            overview: self.active.get(&session.id).map(Self::active_overview),
                            parts: Vec::new(),
                            operations: vec![crate::PartOperation::Confirm { part_ids: visible }],
                        },
                    },
                    Some(&session),
                );
                for input in received_inputs {
                    self.publish_metadata(&input, &session);
                }
                let _ = request.reply.send(Ok(parts));
                self.publish_session(session.id).await?;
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
        result: std::result::Result<
            (tokio::task::Id, engine::ExecutionOutcome),
            tokio::task::JoinError,
        >,
    ) -> Result<()> {
        self.settle_pending = true;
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
                        message_id: active.message.id,
                        result: MessageResult::Failed(format!("execution task failed: {error}")),
                        usage: active.live_usage,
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
        let id = self
            .active
            .iter()
            .find(|(_, a)| a.task_id == task_id && a.message.id == outcome.message_id)
            .map(|(id, _)| *id)
            .ok_or(AppError::Conflict)?;
        let mut active = self.active.remove(&id).ok_or(AppError::Conflict)?;
        let (message, notification) = self
            .store
            .finish_execution(outcome.message_id, outcome.result, outcome.usage)
            .await?;
        if message.result().is_some_and(MessageResult::pauses_queue)
            || (matches!(message.result(), Some(MessageResult::Cancelled))
                && self.store.bot_enabled(id).await?.is_some())
        {
            self.pause_session(id).await?;
        }
        self.dirty_messages.remove(&message.id);
        active.temporary_parts.clear(true);
        active.message.state = message.state.clone();
        let update = crate::MessageUpdate {
            session_id: id,
            message_id: message.id,
            state: Some(message.state.clone()),
            overview: None,
            parts: Vec::new(),
            operations: active.temporary_parts.drain(),
        };
        match Self::active_view(&active) {
            Ok(visible) => self.publish(
                Change::MessageUpdate {
                    update: crate::MessageUpdate {
                        overview: Some(visible.overview.clone()),
                        parts: visible.parts.clone(),
                        ..update
                    },
                },
                Some(&active.session),
            ),
            Err(AshError::App(reason @ AppError::MessageTooLarge { .. })) => {
                // A public read limit must not interrupt committed execution cleanup.
                let change = Change::MessageUpdate { update };
                self.watchers.retain(|_, watcher| {
                    let matches = !watcher
                        .matching(
                            &change,
                            Some(active.session.project_id),
                            Some(id),
                            Some(active.session.root_id),
                        )
                        .is_empty();
                    if matches {
                        watcher.close(reason);
                    }
                    !matches
                });
            }
            Err(error) => return Err(error),
        }
        self.publish(
            Change::QueueChanged { session_id: id },
            Some(&active.session),
        );
        self.publish_session(id).await?;
        if let Some(input) = notification {
            let parent = self.store.session(input.session_id).await?;
            self.publish_agent_input(&parent, input, true).await?;
        }
        if let Some(reply) = active.compact_reply {
            let result = match message.result() {
                Some(MessageResult::Failed(error)) => Err(AshError::Config(error.clone().into())),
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
    fn active_view(active: &ActiveExecution) -> Result<Arc<crate::MessageView>> {
        let overview = Self::active_overview(active);
        let parts = active
            .message
            .parts
            .iter()
            .enumerate()
            .filter(|(_, part)| overview.outside.contains(&part.id))
            .filter_map(|(position, part)| {
                crate::PartView::new(part, crate::PartDurability::Confirmed, position as u64)
            })
            .chain(
                active
                    .temporary_parts
                    .parts
                    .iter()
                    .filter(|part| overview.outside.contains(&part.id))
                    .filter_map(|part| active.temporary_parts.view(part)),
            )
            .collect();
        let mut message = crate::MessageView::with_parts(&active.message, parts, overview);
        match &mut message.state {
            MessageState::Assistant {
                execution: MessageExecution::Running { usage, .. },
            }
            | MessageState::Compaction {
                execution: MessageExecution::Running { usage, .. },
            } => *usage = active.live_usage,
            _ => {}
        }
        let mut bytes = ash_core::ByteCount(0);
        serde_json::to_writer(&mut bytes, &message)
            .map_err(|error| AshError::Storage(error.into()))?;
        if bytes.0 > crate::MESSAGE_BYTES {
            return Err(AppError::MessageTooLarge {
                message_id: active.message.id,
            }
            .into());
        }
        Ok(Arc::new(message))
    }
    fn active_overview(active: &ActiveExecution) -> crate::MessageOverview {
        let mut overview = crate::MessageOverview::from_parts(
            &active.message,
            active.message.parts.iter().map(|part| (part, false)).chain(
                active
                    .temporary_parts
                    .parts
                    .iter()
                    .map(|part| (part, active.temporary_parts.is_active(part))),
            ),
            active
                .message
                .parts
                .iter()
                .rev()
                .find(|part| !part.body.is_internal())
                .map(|part| part.id),
        );
        overview.user_receipts = active
            .message
            .parts
            .iter()
            .enumerate()
            .map(|(position, part)| (position as u64, part))
            .chain(
                active
                    .temporary_parts
                    .parts
                    .iter()
                    .enumerate()
                    .map(|(offset, part)| {
                        (active.temporary_parts.start_position + offset as u64, part)
                    }),
            )
            .filter_map(|(position, part)| {
                let PartBody::Received { input_ids } = &part.body else {
                    return None;
                };
                let input_ids: Vec<_> = input_ids
                    .iter()
                    .copied()
                    .filter(|id| active.user_inputs.contains(id))
                    .collect();
                (!input_ids.is_empty()).then_some(crate::UserReceipt {
                    part_id: part.id,
                    position,
                    input_ids,
                })
            })
            .collect();
        let mut outside: HashSet<_> = overview.outside.iter().copied().collect();
        for receipt in &overview.user_receipts {
            if outside.insert(receipt.part_id) {
                overview.process_count -= 1;
            }
        }
        overview.outside = active
            .message
            .parts
            .iter()
            .chain(&active.temporary_parts.parts)
            .filter(|part| outside.contains(&part.id))
            .map(|part| part.id)
            .collect();
        overview
    }
    fn flush_messages(&mut self) {
        self.next_message_update = None;
        for id in std::mem::take(&mut self.dirty_messages) {
            if let Some((update, session)) = self
                .active
                .values_mut()
                .find(|a| a.message.id == id)
                .map(|active| {
                    let mut state = active.message.state.clone();
                    match &mut state {
                        MessageState::Assistant {
                            execution: MessageExecution::Running { usage, .. },
                        }
                        | MessageState::Compaction {
                            execution: MessageExecution::Running { usage, .. },
                        } => *usage = active.live_usage,
                        _ => {}
                    }
                    (
                        crate::MessageUpdate {
                            session_id: active.session.id,
                            message_id: id,
                            state: Some(state),
                            overview: Some(Self::active_overview(active)),
                            parts: Vec::new(),
                            operations: active.temporary_parts.drain(),
                        },
                        active.session.clone(),
                    )
                })
            {
                self.publish(Change::MessageUpdate { update }, Some(&session));
            }
        }
    }
    pub fn publish(&mut self, change: Change, session: Option<&Session>) {
        if let Change::MessageBaseline { message, .. } = &change {
            if message.delivery().is_some() {
                self.publish(
                    Change::QueueChanged {
                        session_id: message.session_id,
                    },
                    session,
                );
            }
            if let (Some(source), Some(delivery)) = (message.source(), message.delivery()) {
                let text = message
                    .parts
                    .iter()
                    .find_map(|part| match &part.body {
                        crate::PartContent::Text { text } => Some(text.chars().take(160).collect()),
                        _ => None,
                    })
                    .unwrap_or_default();
                self.publish(
                    Change::Communication {
                        preview: crate::CommunicationPreview {
                            id: message.id,
                            session_id: message.session_id,
                            source: source.clone(),
                            delivery: delivery.clone(),
                            created_at: message.created_at.clone(),
                            text,
                        },
                    },
                    session,
                );
            }
        }
        let change = Arc::new(change);
        let source = match change.as_ref() {
            Change::MessageUpdate { update } => self
                .active
                .values()
                .find(|active| active.message.id == update.message_id),
            _ => None,
        };
        let oversized: Vec<_> = source
            .into_iter()
            .flat_map(|active| active.temporary_parts.metadata())
            .filter(|part| part.bytes > crate::MESSAGE_BYTES)
            .collect();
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
            if !registrations.is_empty() {
                if let Change::MessageUpdate { update } = change.as_ref() {
                    if oversized.iter().any(|part| {
                        watcher.wants_part(update.message_id, part, update.overview.as_ref())
                    }) {
                        watcher.close(AppError::MessageTooLarge {
                            message_id: update.message_id,
                        });
                        return false;
                    }
                }
            }
            if let Change::MessageBaseline { range_id, message } = change.as_ref() {
                if registrations.iter().any(|registration| {
                    watcher
                        .ranges
                        .get(registration)
                        .is_some_and(|ranges| ranges.len() >= 128 && !ranges.contains_key(range_id))
                }) {
                    watcher.close(AppError::Overloaded);
                    return false;
                }
                if !registrations.is_empty() && message.is_running() {
                    watcher.active.insert(message.id);
                }
                for registration in &registrations {
                    watcher.ranges.entry(*registration).or_default().insert(
                        range_id.clone(),
                        ReadRange::Messages(HashSet::from([message.id])),
                    );
                }
                if !registrations.is_empty() {
                    watcher.remember_message(message);
                }
            }
            if let Change::MessageUpdate { update } = change.as_ref() {
                if update.state.as_ref().is_some_and(|state| {
                    matches!(
                        state,
                        MessageState::Assistant {
                            execution: MessageExecution::Finished { .. }
                        } | MessageState::Compaction {
                            execution: MessageExecution::Finished { .. }
                        }
                    )
                }) {
                    watcher.active.remove(&update.message_id);
                }
            }
            let publication = if registrations.is_empty() {
                change.clone()
            } else if let Change::MessageUpdate { update } = change.as_ref() {
                Arc::new(Change::MessageUpdate {
                    update: watcher.project_update(update, |id| {
                        source.and_then(|active| {
                            active
                                .temporary_parts
                                .parts
                                .iter()
                                .find(|part| part.id == id)
                                .and_then(|part| active.temporary_parts.view(part))
                                .or_else(|| {
                                    active
                                        .message
                                        .parts
                                        .iter()
                                        .enumerate()
                                        .find(|(_, part)| part.id == id)
                                        .and_then(|(position, part)| {
                                            crate::PartView::new(
                                                part,
                                                crate::PartDurability::Confirmed,
                                                position as u64,
                                            )
                                        })
                                })
                        })
                    }),
                })
            } else {
                change.clone()
            };
            registrations.is_empty()
                || watcher
                    .send(Observed::Change {
                        registrations,
                        change: publication,
                        budget: None,
                    })
                    .is_ok()
        });
    }
    fn publish_metadata(&mut self, message: &Message, session: &Session) {
        self.publish(
            Change::MessageUpdate {
                update: crate::MessageUpdate {
                    session_id: message.session_id,
                    message_id: message.id,
                    state: Some(message.state.clone()),
                    overview: None,
                    parts: Vec::new(),
                    operations: Vec::new(),
                },
            },
            Some(session),
        );
        if let (Some(source), Some(delivery)) = (message.source(), message.delivery()) {
            let text = message
                .parts
                .iter()
                .find_map(|part| match &part.body {
                    PartBody::Text { text } => Some(text.chars().take(160).collect()),
                    _ => None,
                })
                .unwrap_or_default();
            self.publish(
                Change::Communication {
                    preview: crate::CommunicationPreview {
                        id: message.id,
                        session_id: message.session_id,
                        source: source.clone(),
                        delivery: delivery.clone(),
                        created_at: message.created_at.clone(),
                        text,
                    },
                },
                Some(session),
            );
        }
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
    async fn subscribe(
        &mut self,
        observer: u64,
        registration: u64,
        scope: Scope,
        history_limit: crate::HistoryLimit,
    ) -> Result<()> {
        let watcher = self.watchers.get(&observer).ok_or(AppError::NotFound)?;
        if watcher.scopes.contains_key(&registration) {
            return Err(AppError::Overloaded.into());
        }
        self.flush_messages();
        let snapshot = self
            .snapshot_with_limit(scope.clone(), history_limit)
            .await?;
        let watcher = self.watchers.get_mut(&observer).ok_or(AppError::NotFound)?;
        let root = snapshot
            .sessions
            .iter()
            .find(|v| matches!(&scope, Scope::Session {session_id} if *session_id==v.session.id))
            .map(|v| v.session.root_id);
        watcher
            .scopes
            .insert(registration, (scope, root, history_limit));
        let mut ranges = BTreeMap::new();
        if let Some(range) = &snapshot.history {
            ranges.insert(
                range.range_id.clone(),
                ReadRange::Messages(range.message_ids.iter().copied().collect()),
            );
        }
        let extra = snapshot
            .messages
            .iter()
            .filter(|message| {
                snapshot
                    .history
                    .as_ref()
                    .is_none_or(|range| !range.message_ids.contains(&message.id))
            })
            .map(|message| message.id)
            .collect();
        if let Some(range_id) = &snapshot.queue_range_id {
            ranges.insert(range_id.clone(), ReadRange::Messages(extra));
        }
        watcher.ranges.insert(registration, ranges);
        for message in &snapshot.messages {
            watcher.remember_message(message);
        }
        watcher.active.extend(
            snapshot
                .messages
                .iter()
                .filter(|message| message.is_running())
                .map(|message| message.id),
        );
        if let Err(error) = watcher.send(Observed::Snapshot {
            registration,
            snapshot,
            budget: None,
        }) {
            self.watchers.remove(&observer);
            return Err(error);
        }
        Ok(())
    }
    fn prune_observer(&mut self, observer: u64) {
        if let Some(watcher) = self.watchers.get_mut(&observer) {
            watcher.active.retain(|id| watcher.ranges.values().any(|ranges| ranges.values().any(|ids| ids.contains(id))) || self.active.values().any(|active| active.message.id == *id && watcher.scopes.values().any(|(scope, _, _)| matches!(scope, Scope::Session { session_id } if *session_id == active.session.id))));
            watcher.prune_parts();
        }
    }
    fn queue_read(&mut self, read: PendingRead) -> Result<()> {
        if read.request_id.is_empty() || read.request_id.len() > 128 {
            return Err(AppError::Conflict.into());
        }
        let scope = self
            .watchers
            .get(&read.observer)
            .and_then(|watcher| watcher.scopes.get(&read.registration))
            .ok_or(AppError::NotFound)?;
        if !matches!(scope.0, Scope::Session { .. }) {
            return Err(AppError::Forbidden.into());
        }
        if self.reads.len() >= 64 {
            return Err(AppError::Overloaded.into());
        }
        if self.reads.iter().any(|old| {
            old.observer == read.observer
                && old.registration == read.registration
                && old.request_id == read.request_id
        }) {
            return Err(AppError::Conflict.into());
        }
        self.reads.push_back(read);
        Ok(())
    }
    async fn read(
        &mut self,
        observer: u64,
        registration: u64,
        request_id: String,
        request: crate::ReadRequest,
    ) -> Result<()> {
        if request_id.is_empty() || request_id.len() > 128 {
            return Err(AppError::Conflict.into());
        }
        let watcher = self.watchers.get(&observer).ok_or(AppError::NotFound)?;
        let (scope, root, _) = watcher
            .scopes
            .get(&registration)
            .ok_or(AppError::NotFound)?;
        let Scope::Session { session_id } = scope else {
            return Err(AppError::Forbidden.into());
        };
        let session = *session_id;
        let root = root.ok_or(AppError::NotFound)?;
        if watcher
            .ranges
            .get(&registration)
            .is_some_and(|ranges| ranges.len() >= 128)
        {
            return Err(AppError::Overloaded.into());
        }
        self.flush_messages();
        let result = match request {
            crate::ReadRequest::Process {
                session_id,
                message_id,
                position,
            } => match self.store.session(session_id).await {
                Ok(target) if target.root_id == root => {
                    let active = self
                        .active
                        .get(&session_id)
                        .filter(|active| active.message.id == message_id);
                    let temporary = active
                        .map(|active| active.temporary_parts.metadata().collect())
                        .unwrap_or_default();
                    self.store
                        .process_page(session_id, message_id, position, temporary)
                        .await
                        .map(|mut page| {
                            if let Some(active) = active {
                                page.parts.extend(
                                    active
                                        .temporary_parts
                                        .parts
                                        .iter()
                                        .enumerate()
                                        .filter(|(index, _)| {
                                            let position = active.temporary_parts.start_position
                                                + *index as u64;
                                            position >= page.range.start
                                                && position < page.range.end
                                        })
                                        .filter_map(|(_, part)| active.temporary_parts.view(part)),
                                );
                            }
                            crate::ReadPage::Process { page }
                        })
                }
                Ok(_) => Err(AppError::Forbidden.into()),
                Err(error) => Err(error),
            },
            crate::ReadRequest::History {
                branch_id,
                position,
                limit,
            } => self
                .store
                .history_page(session, branch_id, position, limit)
                .await
                .and_then(|mut page| {
                    for message in &mut page.messages {
                        if let Some(active) = self
                            .active
                            .get(&session)
                            .filter(|active| active.message.id == message.id)
                        {
                            *message = Self::active_view(active)?;
                        }
                    }
                    Ok(crate::ReadPage::History {
                        range: page.range(),
                        messages: page.messages,
                    })
                }),
            crate::ReadRequest::Queue { branch_id, after } => self
                .store
                .queue_page(session, branch_id, after)
                .await
                .map(|page| crate::ReadPage::Queue {
                    range_id: uuid::Uuid::new_v4().to_string(),
                    page,
                }),
            crate::ReadRequest::Communications { before } => self
                .store
                .communication_page(root, before)
                .await
                .map(|page| crate::ReadPage::Communications { page }),
            crate::ReadRequest::Message {
                session_id,
                message_id,
            } => match self.store.session(session_id).await {
                Ok(target) if target.root_id == root => {
                    let result = if let Some(active) = self
                        .active
                        .get(&session_id)
                        .filter(|active| active.message.id == message_id)
                    {
                        Self::active_view(active)
                    } else {
                        self.store.public_message(session_id, message_id).await
                    };
                    result.map(|message| crate::ReadPage::Message {
                        range_id: uuid::Uuid::new_v4().to_string(),
                        message,
                    })
                }
                Ok(_) => Err(AppError::Forbidden.into()),
                Err(error) => Err(error),
            },
        };
        let page = result.unwrap_or_else(|error| crate::ReadPage::Error {
            error: crate::ReadError {
                kind: match &error {
                    AshError::App(kind) => *kind,
                    _ => AppError::StorageUnavailable,
                },
                message: error.to_string(),
            },
        });
        let (range_id, range) = match &page {
            crate::ReadPage::Process { page } => (
                Some(page.range.range_id.clone()),
                ReadRange::Process(page.range.clone()),
            ),
            crate::ReadPage::History { range, messages } => (
                Some(range.range_id.clone()),
                ReadRange::Messages(messages.iter().map(|message| message.id).collect()),
            ),
            crate::ReadPage::Queue { range_id, page } => (
                Some(range_id.clone()),
                ReadRange::Messages(page.messages.iter().map(|message| message.id).collect()),
            ),
            crate::ReadPage::Message { range_id, message } => (
                Some(range_id.clone()),
                ReadRange::Messages(HashSet::from([message.id])),
            ),
            _ => (None, ReadRange::Messages(HashSet::new())),
        };
        let active_ids = self
            .active
            .values()
            .map(|active| active.message.id)
            .filter(|id| range.contains(id))
            .collect::<Vec<_>>();
        let watcher = self.watchers.get_mut(&observer).ok_or(AppError::NotFound)?;
        match &page {
            crate::ReadPage::Process { page } => {
                watcher.remember_parts(page.range.message_id, &page.parts)
            }
            crate::ReadPage::History { messages, .. } => {
                for message in messages {
                    watcher.remember_message(message);
                }
            }
            crate::ReadPage::Queue { page, .. } => {
                for message in &page.messages {
                    watcher.remember_message(message);
                }
            }
            crate::ReadPage::Message { message, .. } => watcher.remember_message(message),
            crate::ReadPage::Communications { .. } | crate::ReadPage::Error { .. } => {}
        }
        watcher.send(Observed::Page {
            registration,
            request_id,
            page,
            budget: None,
        })?;
        watcher.active.extend(active_ids);
        if let Some(range_id) = range_id {
            watcher
                .ranges
                .entry(registration)
                .or_default()
                .insert(range_id, range);
        }
        Ok(())
    }
    async fn snapshot(&self, scope: Scope) -> Result<Snapshot> {
        self.snapshot_with_limit(scope, crate::HistoryLimit::default())
            .await
    }
    async fn snapshot_with_limit(
        &self,
        scope: Scope,
        history_limit: crate::HistoryLimit,
    ) -> Result<Snapshot> {
        let mut snapshot = Snapshot {
            scope: scope.clone(),
            projects: Vec::new(),
            sessions: Vec::new(),
            branches: Vec::new(),
            messages: Vec::new(),
            history: None,
            queue_next: None,
            queue_range_id: None,
            communications: crate::CommunicationPage {
                entries: Vec::new(),
                before: None,
            },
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
                let page = self
                    .store
                    .history_page(
                        session_id,
                        session.selected_branch_id,
                        crate::HistoryPosition::Latest,
                        history_limit,
                    )
                    .await?;
                snapshot.history = Some(page.range());
                snapshot.messages = page.messages;
                let queue = self
                    .store
                    .queue_page(session_id, session.selected_branch_id, None)
                    .await?;
                snapshot.queue_next = queue.next;
                snapshot.queue_range_id = Some(uuid::Uuid::new_v4().to_string());
                snapshot.messages.extend(queue.messages);
                snapshot.communications =
                    self.store.communication_page(session.root_id, None).await?;
                for message in &mut snapshot.messages {
                    if let Some(active) = self
                        .active
                        .get(&message.session_id)
                        .filter(|a| a.message.id == message.id)
                    {
                        *message = Self::active_view(active)?;
                    }
                }
                if let Some(active) = self.active.get(&session_id) {
                    if !snapshot
                        .messages
                        .iter()
                        .any(|message| message.id == active.message.id)
                    {
                        snapshot.messages.push(Self::active_view(active)?);
                    }
                }
            }
        }
        Ok(snapshot)
    }
    async fn withdraw(&mut self, session_id: SessionId, message_id: MessageId) -> Result<()> {
        if self
            .active
            .values()
            .any(|active| active.reservations.contains_key(&message_id))
            || self.branch_pending.contains_key(&session_id)
        {
            return Err(AppError::Busy.into());
        }
        let message = self.store.withdraw(session_id, message_id).await?;
        let session = self.store.session(session_id).await?;
        self.publish(
            Change::MessageBaseline {
                range_id: uuid::Uuid::new_v4().to_string(),
                message: Arc::new(crate::MessageView::new(&message)),
            },
            Some(&session),
        );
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
                let limits = self
                    .watchers
                    .values()
                    .flat_map(|watcher| watcher.scopes.values())
                    .filter(|(scope, _, _)| *scope == snapshot.scope)
                    .map(|(_, _, limit)| *limit)
                    .collect::<std::collections::BTreeSet<_>>();
                let mut snapshots = BTreeMap::new();
                for limit in limits {
                    let page = if limit == crate::HistoryLimit::default() {
                        snapshot.clone()
                    } else {
                        self.snapshot_with_limit(snapshot.scope.clone(), limit)
                            .await?
                    };
                    snapshots.insert(limit, page);
                }
                // Existing subscriptions receive an authoritative path replacement at the same boundary.
                for watcher in self.watchers.values() {
                    for (registration, (scope, _, limit)) in &watcher.scopes {
                        if *scope == snapshot.scope {
                            let _ = watcher.send(Observed::Snapshot {
                                registration: *registration,
                                snapshot: snapshots[limit].clone(),
                                budget: None,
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

    // Automatic inputs may wake an idle Bot, but never lift a pause or Stop barrier.
    pub(crate) async fn wake_bot(&mut self, session: &Session) -> Result<()> {
        if self.store.bot_enabled(session.id).await? == Some(true)
            && !self.scheduler.is_paused(&session.id)
            && !self.is_stopping(session)
        {
            self.scheduler.enable(session.id);
        }
        Ok(())
    }

    // Pausing a queue revokes a Bot's durable automatic permission, not its children's work.
    pub(crate) async fn pause_session(&mut self, id: SessionId) -> Result<()> {
        if self.store.bot_enabled(id).await? == Some(true) {
            self.store.set_bot_enabled(id, false).await?;
        }
        self.scheduler.pause(id);
        Ok(())
    }

    async fn stop(
        &mut self,
        root_id: SessionId,
        reply: Reply<()>,
    ) -> std::result::Result<(), (AshError, Reply<()>)> {
        match self.store.session(root_id).await {
            Ok(session) if session.parent_id.is_none() => {
                if let Err(error) = self.pause_session(root_id).await {
                    return Err((error, reply));
                }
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
    pub(crate) async fn resume(&mut self, root_id: SessionId) -> Result<()> {
        let root = self.store.session(root_id).await?;
        if root.parent_id.is_some() {
            return Err(AppError::Forbidden.into());
        }
        if self.is_stopping(&root) {
            return Err(AppError::Busy.into());
        }
        if self.store.bot_enabled(root_id).await? == Some(false) {
            self.store.set_bot_enabled(root_id, true).await?;
        }
        for session in self.store.sessions(None, Some(root_id)).await? {
            if self.store.queued_count(session.id).await? > 0 {
                self.scheduler
                    .authorize(session.id, storage::StartPermission::Resume);
                self.publish_session(session.id).await?;
            } else {
                self.scheduler.disable(session.id);
                if session.id == root_id {
                    self.publish_session(session.id).await?;
                }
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
                    Change::MessageBaseline {
                        range_id: uuid::Uuid::new_v4().to_string(),
                        message: Arc::new(crate::MessageView::new(&message)),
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
        if self.active.contains_key(&session_id) || self.branch_pending.contains_key(&session_id) {
            return Err(AppError::Busy.into());
        }
        self.models
            .context_window(&model)
            .map_err(|e| AshError::Config(e.into()))?;
        let mut session = self.store.session(session_id).await?;
        session.config.model = ash_core::ModelId::new(model);
        self.store.set_session_model(session, expected).await?;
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
    async fn set_archived(
        &mut self,
        session_id: SessionId,
        value: bool,
        expected: u64,
    ) -> Result<()> {
        if self.branch_pending.contains_key(&session_id) {
            return Err(AppError::Busy.into());
        }
        let mut session = self.store.session(session_id).await?;
        session.archived = value;
        self.store.update_session(session, expected).await?;
        self.publish_session(session_id).await
    }
    async fn save_extensions(&mut self, config: crate::ExtensionConfiguration) -> Result<()> {
        let path = self.resources.config.data_dir.join("extensions.json");
        let (skills, mcp) =
            tokio::task::spawn_blocking(move || crate::settings::write_extensions(&path, config))
                .await
                .map_err(|error| AshError::Config(error.into()))??;
        if skills {
            self.resources.skills.refresh();
        }
        if mcp {
            self.resources.mcp.refresh();
        }
        Ok(())
    }
    async fn save_models(&mut self, config: crate::ModelConfiguration) -> Result<()> {
        let path = self.resources.config.data_dir.join("model.yaml");
        let models =
            tokio::task::spawn_blocking(move || crate::settings::write_models(&path, config))
                .await
                .map_err(|error| AshError::Config(error.into()))?
                .map_err(|error| AshError::Config(error.into()))?;
        let selected = models
            .select(None, Some(&self.selected))
            .map_err(|error| AshError::Config(error.into()))?;
        self.models = Arc::new(models);
        self.set_default(selected).await
    }
    async fn set_child_default(&mut self, model: Option<String>) -> Result<()> {
        if let Some(model) = model.as_deref() {
            self.models
                .context_window(model)
                .map_err(|e| AshError::Config(e.into()))?;
        }
        self.store
            .set_optional_preference("child_model".into(), model)
            .await
    }
    async fn set_default(&mut self, model: String) -> Result<()> {
        self.models
            .context_window(&model)
            .map_err(|e| AshError::Config(e.into()))?;
        self.store
            .set_preference("model".into(), model.clone())
            .await?;
        self.selected = model;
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
        self.settle_agent_waits().await;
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
        for wait in self.host_waits.drain(..) {
            let _ = wait.reply.send(Err(AshError::Cancelled));
        }
        for wait in self.agent_waits.drain(..) {
            let _ = wait.reply.send(Err(AshError::Cancelled));
        }
    }
}

#[cfg(test)]
mod step_tests {
    use super::*;
    use ash_core::{SummaryProgress, ToolCallId, ToolProgress};

    #[test]
    fn scheduler_wake_does_not_authorize_a_paused_queue() {
        let mut scheduler = Scheduler::default();
        let id = SessionId::new();
        scheduler.enable(id);
        scheduler.pause(id);

        scheduler.wake();

        assert!(scheduler.take_pending());
        assert!(scheduler.is_paused(&id));
        assert!(scheduler.permission(id).is_none());
        assert_eq!(scheduler.len(), 0);
    }

    #[tokio::test]
    async fn process_baseline_and_later_operations_share_the_runtime_order() {
        use ash_agent::engine::PartChange;
        let (_dir, mut runtime, context, _) = inbox_fixture().await;
        let (watcher, mut receiver, _) = Watcher::new();
        runtime.watchers.insert(1, watcher);
        runtime
            .subscribe(
                1,
                1,
                Scope::Session {
                    session_id: context.session_id,
                },
                crate::HistoryLimit::default(),
            )
            .await
            .unwrap();
        assert!(matches!(
            receiver.recv().await,
            Some(Observed::Snapshot { .. })
        ));
        let message_id = context.message_id;
        let mut text = Part::text("first");
        let call_id = ToolCallId::new();
        let mut tool = Part::new(PartBody::Tool {
            preview: Default::default(),
            call_id: call_id.clone(),
            name: "bash".into(),
            progress: ToolProgress::Running {
                input: serde_json::json!({"command":"true"}),
            },
        });
        let answer = Part::text("answer");
        runtime
            .engine_event(EngineEvent::Change {
                message_id,
                changes: vec![
                    PartChange::Put(Box::new(text.clone())),
                    PartChange::Put(Box::new(tool.clone())),
                    PartChange::Put(Box::new(answer.clone())),
                ],
                usage: Usage::default(),
            })
            .await
            .unwrap();
        runtime.flush_messages();
        while receiver.try_recv().is_ok() {}
        runtime
            .queue_read(PendingRead {
                observer: 1,
                registration: 1,
                request_id: "process".into(),
                request: crate::ReadRequest::Process {
                    session_id: context.session_id,
                    message_id,
                    position: crate::ProcessPosition::Latest,
                },
            })
            .unwrap();
        // Events accepted while the request is queued belong in its baseline.
        runtime
            .engine_event(EngineEvent::Change {
                message_id,
                changes: vec![PartChange::Append {
                    part_id: text.id,
                    text: " before baseline".into(),
                }],
                usage: Usage::default(),
            })
            .await
            .unwrap();
        tool.body = PartBody::Tool {
            preview: Default::default(),
            call_id,
            name: "bash".into(),
            progress: ToolProgress::Finished {
                input: serde_json::json!({"command":"true"}),
                result: Ok(ToolOutput::from("done")),
            },
        };
        runtime
            .engine_event(EngineEvent::Tool {
                message_id,
                part: Box::new(tool.clone()),
            })
            .await
            .unwrap();
        let read = runtime.reads.pop_front().unwrap();
        runtime
            .read(
                read.observer,
                read.registration,
                read.request_id,
                read.request,
            )
            .await
            .unwrap();
        // Do not consume the baseline yet: subsequent events must remain behind it.
        runtime
            .engine_event(EngineEvent::Change {
                message_id,
                changes: vec![PartChange::Append {
                    part_id: text.id,
                    text: " after baseline".into(),
                }],
                usage: Usage::default(),
            })
            .await
            .unwrap();
        runtime.flush_messages();
        if let PartBody::Text { text } = &mut text.body {
            *text = "first before baseline after baseline".into();
        }
        let parts: Arc<[Part]> = vec![text.clone(), tool.clone(), answer.clone()].into();
        runtime
            .engine_event(EngineEvent::Stage {
                message_id,
                parts: parts.clone(),
            })
            .await
            .unwrap();
        let (reply, committed) = oneshot::channel();
        runtime
            .commit(CommitRequest {
                message_id,
                part_ids: parts.iter().map(|part| part.id).collect(),
                usage: Usage::default(),
                reply,
            })
            .await
            .unwrap();
        committed.await.unwrap().unwrap();
        let revoked = Part::text("must not survive cancellation");
        runtime
            .engine_event(EngineEvent::Change {
                message_id,
                changes: vec![PartChange::Put(Box::new(revoked.clone()))],
                usage: Usage::default(),
            })
            .await
            .unwrap();
        runtime.flush_messages();
        let task_id = runtime.active[&context.session_id].task_id;
        runtime
            .completed(Ok((
                task_id,
                engine::ExecutionOutcome {
                    message_id,
                    result: MessageResult::Cancelled,
                    usage: Usage::default(),
                },
            )))
            .await
            .unwrap();
        #[derive(Debug, PartialEq, Eq)]
        enum ProcessEvent {
            Baseline,
            Append,
            Confirmed,
            Removed,
            Finished,
        }
        let mut events = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            match event {
                Observed::Page {
                    page: crate::ReadPage::Process { page },
                    ..
                } => {
                    assert!(
                        matches!(&page.parts.iter().find(|part|part.id == text.id).unwrap().body, crate::PartContent::Text { text } if text == "first before baseline")
                    );
                    assert!(matches!(
                        &page
                            .parts
                            .iter()
                            .find(|part| part.id == tool.id)
                            .unwrap()
                            .body,
                        crate::PartContent::Tool {
                            progress: crate::ToolProgressView::Finished { .. },
                            ..
                        }
                    ));
                    events.push(ProcessEvent::Baseline);
                }
                Observed::Change { change, .. } => {
                    if let Change::MessageUpdate { update } = change.as_ref() {
                        for operation in &update.operations {
                            match operation {
                                crate::PartOperation::Append {
                                    part_id,
                                    text: delta,
                                    ..
                                } if *part_id == text.id => {
                                    assert_eq!(delta, " after baseline");
                                    events.push(ProcessEvent::Append);
                                }
                                crate::PartOperation::Confirm { part_ids } => {
                                    assert_eq!(
                                        part_ids,
                                        &parts.iter().map(|part| part.id).collect::<Vec<_>>()
                                    );
                                    assert!(
                                        update.parts.is_empty(),
                                        "Confirm does not resend loaded bodies"
                                    );
                                    events.push(ProcessEvent::Confirmed);
                                }
                                crate::PartOperation::Remove { part_ids }
                                    if part_ids.contains(&revoked.id) =>
                                {
                                    events.push(ProcessEvent::Removed);
                                }
                                _ => {}
                            }
                        }
                        if matches!(
                            &update.state,
                            Some(MessageState::Assistant {
                                execution: MessageExecution::Finished { .. }
                            })
                        ) {
                            assert_eq!(update.overview.as_ref().unwrap().outside, vec![answer.id]);
                            events.push(ProcessEvent::Finished);
                        }
                    }
                }
                _ => {}
            }
        }
        assert_eq!(
            events,
            [
                ProcessEvent::Baseline,
                ProcessEvent::Append,
                ProcessEvent::Confirmed,
                ProcessEvent::Removed,
                ProcessEvent::Finished
            ]
        );
        runtime.tasks.abort_all();
        runtime.store.close().await.unwrap();
    }

    #[tokio::test]
    async fn resume_authorizes_one_injected_execution_and_preserves_future_followups() {
        let (_dir, mut runtime, context, _) = inbox_fixture().await;
        let active = runtime.active.remove(&context.session_id).unwrap();
        active.cancellation.cancel();
        runtime
            .store
            .finish_execution(
                context.message_id,
                MessageResult::Stopped(ash_core::StopReason::EndTurn),
                Usage::default(),
            )
            .await
            .unwrap();
        let branch = active.session.selected_branch_id;
        let (first, _) = runtime
            .store
            .send_mode(
                branch,
                MessageId::new(),
                "report to resume".into(),
                None,
                None,
                ash_core::InputMode::Inject,
            )
            .await
            .unwrap();
        runtime
            .scheduler
            .authorize(context.session_id, storage::StartPermission::Resume);
        runtime.scheduler.enable(context.session_id);
        runtime.dispatch().await.unwrap();
        let execution = runtime.active[&context.session_id].message.id;
        assert!(matches!(
            runtime.store.message(first.id).await.unwrap().delivery(),
            Some(ash_core::Delivery::Claimed { .. })
        ));
        runtime.close_inbox(execution).unwrap();
        let (later, _) = runtime
            .store
            .send_mode(
                branch,
                MessageId::new(),
                "report during final response".into(),
                None,
                None,
                ash_core::InputMode::Inject,
            )
            .await
            .unwrap();
        runtime
            .store
            .finish_execution(
                execution,
                MessageResult::Stopped(ash_core::StopReason::EndTurn),
                Usage::default(),
            )
            .await
            .unwrap();
        assert!(runtime
            .store
            .claim_authorized(
                branch,
                runtime.scheduler.permission(context.session_id).unwrap()
            )
            .await
            .unwrap()
            .is_none());
        assert!(runtime.store.message(later.id).await.unwrap().is_pending());
        let (task, _) = runtime
            .store
            .send(
                branch,
                MessageId::new(),
                "next active task".into(),
                None,
                None,
            )
            .await
            .unwrap();
        let (claimed, _) = runtime
            .store
            .claim_authorized(
                branch,
                runtime.scheduler.permission(context.session_id).unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.id, task.id);
        assert!(runtime.store.message(later.id).await.unwrap().is_pending());
        runtime.tasks.abort_all();
        runtime.store.close().await.unwrap();
    }

    async fn inbox_fixture() -> (tempfile::TempDir, Runtime, ToolContext, Session) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let root = crate::tests::store_root(&store, dir.path()).await;
        let session = store.session(root).await.unwrap();
        let mut child = session.clone();
        child.id = SessionId::new();
        child.parent_id = Some(root);
        child.selected_branch_id = BranchId::new();
        store.create_session(child.clone()).await.unwrap();
        store
            .send(
                session.selected_branch_id,
                MessageId::new(),
                "start".into(),
                None,
                None,
            )
            .await
            .unwrap();
        let (_, execution) = store
            .claim(session.selected_branch_id)
            .await
            .unwrap()
            .unwrap();
        store
            .send(
                child.selected_branch_id,
                MessageId::new(),
                "child work".into(),
                None,
                None,
            )
            .await
            .unwrap();
        let (sender, _) = mpsc::channel(1);
        let resources = Arc::new(Resources::new(
            Arc::new(AppConfig {
                data_dir: dir.path().into(),
                ..Default::default()
            }),
            sender.downgrade(),
            Arc::new(Semaphore::new(1024)),
        ));
        let models = Arc::new(Models::from_config(serde_json::from_value(serde_json::json!({"providers":{"p":{"api_key":"fixture","models":{"m":{"protocol":"openai","context_window":200000}}}}})).unwrap()).unwrap());
        let mut runtime = Runtime::new(store, resources, "p/m".into(), models);
        let task = runtime.tasks.spawn(std::future::pending());
        let cancellation = CancellationToken::new();
        let context = ToolContext {
            session_id: root,
            message_id: execution.id,
            part_id: PartId::new(),
            cancellation: cancellation.clone(),
            deadline: None,
        };
        runtime.active.insert(
            root,
            ActiveExecution {
                message: execution.as_ref().clone(),
                temporary_parts: Default::default(),
                live_usage: Usage::default(),
                session,
                cancellation,
                task_id: task.id(),
                compact_reply: None,
                reservations: Default::default(),
                user_inputs: Default::default(),
                receiving: Receiving::Open,
                staged: None,
            },
        );
        runtime.scheduler.enable(root);
        runtime.scheduler.enable(child.id);
        (dir, runtime, context, child)
    }
    #[tokio::test]
    async fn host_waits_reclaim_closed_receivers_before_checking_capacity() {
        let (_dir, mut runtime, context, child) = inbox_fixture().await;
        let owner = context.session_id;
        let source_id: MessageId = runtime
            .store
            .call(move |c| {
                c.query_row(
                    "SELECT id FROM messages WHERE session_id=?1 AND role='user' LIMIT 1",
                    [owner.to_string()],
                    |row| row.get::<_, String>(0),
                )
                .map_err(|error| AshError::Storage(error.into()))
            })
            .await
            .unwrap()
            .parse()
            .unwrap();
        let source = ash_core::MessageRef {
            session_id: owner,
            message_id: source_id,
            part_id: None,
        };
        let request = crate::WaitAgents {
            agent_ids: Some(vec![child.id]),
            timeout: Some(300),
        };
        let mut receivers = Vec::new();
        for _ in 0..128 {
            let (reply, receiver) = oneshot::channel();
            runtime
                .wait_host(
                    uuid::Uuid::new_v4(),
                    source.clone(),
                    request.clone(),
                    CancellationToken::new(),
                    reply,
                )
                .await;
            receivers.push(receiver);
        }
        assert_eq!(runtime.host_waits.len(), 128);
        drop(receivers);
        // A dropped future closes its reply without going through CancelWait or settle.
        let (reply, mut receiver) = oneshot::channel();
        runtime
            .wait_host(
                uuid::Uuid::new_v4(),
                source,
                request,
                CancellationToken::new(),
                reply,
            )
            .await;
        assert!(
            matches!(
                receiver.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            ),
            "a live wait must be registered instead of receiving Overloaded for abandoned waits"
        );
        assert_eq!(runtime.host_waits.len(), 1);
        drop(receiver);
        runtime.settle_agent_waits().await;
        assert!(runtime.host_waits.is_empty());
        runtime.tasks.abort_all();
        runtime.store.close().await.unwrap();
    }

    #[tokio::test]
    async fn host_waits_are_bounded_release_on_cancel_and_never_discount_execution_capacity() {
        let (_dir, mut runtime, context, child) = inbox_fixture().await;
        let owner = context.session_id;
        let source_id: MessageId = runtime
            .store
            .call(move |c| {
                c.query_row(
                    "SELECT id FROM messages WHERE session_id=?1 AND role='user' LIMIT 1",
                    [owner.to_string()],
                    |row| row.get::<_, String>(0),
                )
                .map_err(|error| AshError::Storage(error.into()))
            })
            .await
            .unwrap()
            .parse()
            .unwrap();
        let source = ash_core::MessageRef {
            session_id: owner,
            message_id: source_id,
            part_id: None,
        };
        for _ in 1..32 {
            let mut session = child.clone();
            session.id = SessionId::new();
            session.selected_branch_id = BranchId::new();
            runtime.store.create_session(session.clone()).await.unwrap();
            runtime
                .store
                .send(
                    session.selected_branch_id,
                    MessageId::new(),
                    "held".into(),
                    None,
                    None,
                )
                .await
                .unwrap();
            let (_, message) = runtime
                .store
                .claim(session.selected_branch_id)
                .await
                .unwrap()
                .unwrap();
            let task = runtime.tasks.spawn(std::future::pending());
            runtime.active.insert(
                session.id,
                ActiveExecution {
                    message: message.as_ref().clone(),
                    session,
                    task_id: task.id(),
                    cancellation: CancellationToken::new(),
                    temporary_parts: Default::default(),
                    live_usage: Usage::default(),
                    compact_reply: None,
                    reservations: Default::default(),
                    user_inputs: Default::default(),
                    receiving: Receiving::Open,
                    staged: None,
                },
            );
        }
        assert!(runtime.at_capacity());
        let permits = (
            runtime.limits.models.available_permits(),
            runtime.limits.tools.available_permits(),
        );
        let cancellation = CancellationToken::new();
        let mut receivers = Vec::new();
        for _ in 0..128 {
            let (reply, receiver) = oneshot::channel();
            runtime
                .wait_host(
                    uuid::Uuid::new_v4(),
                    source.clone(),
                    crate::WaitAgents {
                        agent_ids: Some(vec![child.id]),
                        timeout: Some(300),
                    },
                    cancellation.clone(),
                    reply,
                )
                .await;
            receivers.push(receiver);
        }
        assert_eq!(runtime.host_waits.len(), 128);
        assert!(runtime.agent_waits.is_empty());
        assert!(runtime.at_capacity());
        assert_eq!(
            (
                runtime.limits.models.available_permits(),
                runtime.limits.tools.available_permits()
            ),
            permits
        );
        let (reply, receiver) = oneshot::channel();
        runtime
            .wait_host(
                uuid::Uuid::new_v4(),
                source,
                crate::WaitAgents {
                    agent_ids: Some(vec![child.id]),
                    timeout: None,
                },
                CancellationToken::new(),
                reply,
            )
            .await;
        assert!(matches!(
            receiver.await.unwrap(),
            Err(AshError::App(AppError::Overloaded))
        ));
        cancellation.cancel();
        runtime.settle_agent_waits().await;
        assert!(runtime.host_waits.is_empty());
        for receiver in receivers {
            assert!(matches!(receiver.await.unwrap(), Err(AshError::Cancelled)));
        }
        runtime.tasks.abort_all();
        runtime.store.close().await.unwrap();
    }

    #[tokio::test]
    async fn extension_save_invalidates_sources_even_when_the_caller_drops_its_reply() {
        use ash_core::Extension;
        let (dir, mut runtime, _, _) = inbox_fixture().await;
        let skill = dir.path().join(".agents/skills/review");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: review\ndescription: review fixture\n---\nReview carefully.",
        )
        .unwrap();
        let cancellation = CancellationToken::new();
        let preparation = ash_core::PrepareContext {
            session_id: SessionId::new(),
            message_id: MessageId::new(),
            working_directory: dir.path(),
            cancellation: &cancellation,
            boundary: ash_core::PrepareBoundary::ModelRequest,
        };
        let before = runtime
            .resources
            .skills
            .prepare(&preparation)
            .await
            .unwrap();
        assert!(before.sections.iter().any(|section| matches!(section,
            ash_core::ContextUpdate::SkillCatalog { entries } if entries.iter().any(|skill| skill.name == "review"))));
        let config = crate::ExtensionConfiguration {
            disabled_skills: ["review".to_owned()].into(),
            ..Default::default()
        };
        let (reply, response) = oneshot::channel();
        drop(response);
        runtime
            .handle(Command::SaveExtensions { config, reply })
            .await
            .unwrap();
        let after = runtime
            .resources
            .skills
            .prepare(&preparation)
            .await
            .unwrap();
        assert!(after.sections.iter().all(|section| !matches!(section,
            ash_core::ContextUpdate::SkillCatalog { entries } if entries.iter().any(|skill| skill.name == "review"))));
        assert!(
            crate::settings::read_extensions(&dir.path().join("extensions.json"))
                .unwrap()
                .disabled_skills
                .contains("review")
        );
        runtime.tasks.abort_all();
        runtime.store.close().await.unwrap();
    }

    async fn register_wait(
        runtime: &mut Runtime,
        context: ToolContext,
        target: SessionId,
    ) -> oneshot::Receiver<Result<ToolOutput>> {
        let (reply, receiver) = oneshot::channel();
        runtime
            .wait_agent(
                context,
                crate::waiting::WaitArgs {
                    agent_ids: Some(vec![target]),
                    timeout: Some(1),
                },
                reply,
            )
            .await;
        receiver
    }
    fn wait_reason(output: ToolOutput) -> String {
        let value: serde_json::Value = serde_json::from_str(&output.text).unwrap();
        assert!(!value.as_object().unwrap().contains_key("messages"));
        value["reason"].as_str().unwrap().to_owned()
    }
    #[tokio::test]
    async fn receipts_and_context_do_not_hide_the_latest_displayable_step() {
        let (_dir, mut runtime, context, _) = inbox_fixture().await;
        let active = runtime.active.get_mut(&context.session_id).unwrap();
        let text = Part::text("latest answer");
        let receipt = Part::new(PartBody::Received {
            input_ids: vec![MessageId::new()],
        });
        active
            .message
            .confirm(vec![text.clone(), receipt.clone()], Usage::default())
            .unwrap();
        assert_eq!(active.current_step().unwrap().id, text.id);
        active.temporary_parts.put(receipt, true).unwrap();
        active
            .temporary_parts
            .put(
                Part::new(PartBody::ContextBaseline {
                    values: vec![],
                    system: String::new(),
                }),
                true,
            )
            .unwrap();
        assert_eq!(active.current_step().unwrap().id, text.id);
        let later = Part::text("later temporary output");
        active.temporary_parts.put(later.clone(), true).unwrap();
        assert_eq!(active.current_step().unwrap().id, later.id);
        active.temporary_parts.clear(true);
        assert_eq!(active.current_step().unwrap().id, text.id);
    }
    #[tokio::test(start_paused = true)]
    async fn followup_waits_while_steer_and_inject_are_received_in_queue_order() {
        let (_dir, mut runtime, context, child) = inbox_fixture().await;
        let branch = runtime.active[&context.session_id].message.branch_id;
        let mut waiting = register_wait(&mut runtime, context.clone(), child.id).await;
        let followup = MessageId::new();
        runtime
            .send_user_input(
                branch,
                followup,
                "next task".into(),
                None,
                ash_core::InputMode::Followup,
            )
            .await
            .unwrap();
        runtime.settle_agent_waits().await;
        let result = waiting.try_recv();
        assert!(
            matches!(result, Err(oneshot::error::TryRecvError::Empty)),
            "followup unexpectedly released the wait: {result:?}"
        );
        assert!(runtime
            .receive_inputs(context.message_id)
            .await
            .unwrap()
            .is_none());

        let steer = MessageId::new();
        let inject = MessageId::new();
        for (id, mode) in [
            (steer, ash_core::InputMode::Steer),
            (inject, ash_core::InputMode::Inject),
        ] {
            runtime
                .send_user_input(branch, id, "current context".into(), None, mode)
                .await
                .unwrap();
        }
        runtime.settle_agent_waits().await;
        assert_eq!(
            wait_reason(waiting.await.unwrap().unwrap()),
            "input_available"
        );
        let batch = runtime
            .receive_inputs(context.message_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            batch
                .inputs
                .iter()
                .map(|input| input.id)
                .collect::<Vec<_>>(),
            [steer, inject]
        );
        assert!(runtime.store.message(followup).await.unwrap().is_pending());
        let receipt = batch.part();
        let active = runtime.active.get_mut(&context.session_id).unwrap();
        active
            .temporary_parts
            .stage(std::slice::from_ref(&receipt), false)
            .unwrap();
        let overview = Runtime::active_overview(active);
        assert_eq!(
            overview.user_receipts,
            [crate::UserReceipt {
                part_id: receipt.id,
                position: 0,
                input_ids: vec![steer, inject]
            }]
        );
        assert!(overview.outside.contains(&receipt.id));
        assert_eq!(overview.process_count, 0);
        runtime.tasks.abort_all();
        runtime.store.close().await.unwrap();
    }
    #[tokio::test]
    async fn stopping_accepts_original_promoted_submission_retry_but_rejects_conflicts_and_new_inputs(
    ) {
        let (_dir, mut runtime, context, _) = inbox_fixture().await;
        let branch = runtime.active[&context.session_id].message.branch_id;
        let input = MessageId::new();
        runtime
            .send_user_input(
                branch,
                input,
                "next task".into(),
                None,
                ash_core::InputMode::Followup,
            )
            .await
            .unwrap();
        runtime
            .promote_input(branch, input, context.message_id)
            .await
            .unwrap();
        assert_eq!(
            runtime.store.message(input).await.unwrap().input_mode(),
            Some(ash_core::InputMode::Steer)
        );

        runtime.stop_scope(context.session_id, None);
        assert!(runtime.is_stopping(&runtime.active[&context.session_id].session));
        runtime
            .send_user_input(
                branch,
                input,
                "next task".into(),
                None,
                ash_core::InputMode::Followup,
            )
            .await
            .unwrap();
        assert!(matches!(
            runtime
                .send_user_input(
                    branch,
                    input,
                    "next task".into(),
                    None,
                    ash_core::InputMode::Steer
                )
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        assert!(matches!(
            runtime
                .send_user_input(
                    branch,
                    input,
                    "changed".into(),
                    None,
                    ash_core::InputMode::Followup
                )
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        let new_input = MessageId::new();
        assert!(matches!(
            runtime
                .send_user_input(
                    branch,
                    new_input,
                    "new task".into(),
                    None,
                    ash_core::InputMode::Followup
                )
                .await,
            Err(AshError::App(AppError::Busy))
        ));
        assert!(matches!(
            runtime.store.message(new_input).await,
            Err(AshError::App(AppError::NotFound))
        ));
        assert!(runtime.store.message(input).await.unwrap().is_pending());
        assert!(!runtime.scheduler.is_enabled(&context.session_id));
        runtime.tasks.abort_all();
        runtime.store.close().await.unwrap();
    }

    #[tokio::test]
    async fn repeated_promotion_does_not_publish_or_advance_revision() {
        let (_dir, mut runtime, context, _) = inbox_fixture().await;
        let branch = runtime.active[&context.session_id].message.branch_id;
        let input = MessageId::new();
        runtime
            .send_user_input(
                branch,
                input,
                "next task".into(),
                None,
                ash_core::InputMode::Followup,
            )
            .await
            .unwrap();
        let (watcher, mut receiver, _) = Watcher::new();
        runtime.watchers.insert(1, watcher);
        runtime
            .subscribe(
                1,
                1,
                Scope::Session {
                    session_id: context.session_id,
                },
                crate::HistoryLimit::default(),
            )
            .await
            .unwrap();
        assert!(matches!(
            receiver.recv().await,
            Some(Observed::Snapshot { .. })
        ));
        // Model a client that has loaded this queued input.
        runtime
            .watchers
            .get_mut(&1)
            .unwrap()
            .ranges
            .entry(1)
            .or_default()
            .insert("queue".into(), ReadRange::Messages(HashSet::from([input])));
        let before = runtime
            .store
            .session(context.session_id)
            .await
            .unwrap()
            .revision;
        runtime
            .promote_input(branch, input, context.message_id)
            .await
            .unwrap();
        assert!(matches!(
            receiver.recv().await,
            Some(Observed::Change { change, .. })
                if matches!(change.as_ref(), Change::QueueChanged { session_id } if *session_id == context.session_id)
        ));
        assert!(matches!(
            receiver.recv().await,
            Some(Observed::Change { change, .. })
                if matches!(change.as_ref(), Change::MessageBaseline { message, .. } if message.id == input)
        ));
        assert!(matches!(
            receiver.recv().await,
            Some(Observed::Change { change, .. })
                if matches!(change.as_ref(), Change::Session { view } if view.session.revision == before + 1)
        ));
        runtime
            .promote_input(branch, input, context.message_id)
            .await
            .unwrap();
        assert_eq!(
            runtime
                .store
                .session(context.session_id)
                .await
                .unwrap()
                .revision,
            before + 1
        );
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        runtime.tasks.abort_all();
        runtime.store.close().await.unwrap();
    }

    #[tokio::test]
    async fn stopping_rejects_submission_header_conflicts_without_loading_parts() {
        let (_dir, mut runtime, context, _) = inbox_fixture().await;
        let branch = runtime.active[&context.session_id].message.branch_id;
        let input = MessageId::new();
        runtime
            .send_user_input(
                branch,
                input,
                "next task".into(),
                None,
                ash_core::InputMode::Followup,
            )
            .await
            .unwrap();
        runtime
            .store
            .call(move |c| {
                c.execute_batch("DROP TRIGGER message_part_update;")
                    .map_err(|error| AshError::Storage(error.into()))?;
                c.execute(
                    "UPDATE message_parts SET payload='broken' WHERE message_id=?1",
                    [input.to_string()],
                )
                .map_err(|error| AshError::Storage(error.into()))?;
                Ok(())
            })
            .await
            .unwrap();
        runtime.stop_scope(context.session_id, None);
        assert!(matches!(
            runtime
                .send_user_input(
                    branch,
                    input,
                    "next task".into(),
                    None,
                    ash_core::InputMode::Steer
                )
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        runtime.tasks.abort_all();
        runtime.store.close().await.unwrap();
    }

    #[tokio::test]
    async fn promotion_rejects_a_closed_or_different_execution_without_changing_the_input() {
        let (_dir, mut runtime, context, _) = inbox_fixture().await;
        let branch = runtime.active[&context.session_id].message.branch_id;
        let input = MessageId::new();
        runtime
            .send_user_input(
                branch,
                input,
                "next task".into(),
                None,
                ash_core::InputMode::Followup,
            )
            .await
            .unwrap();
        assert!(matches!(
            runtime.promote_input(branch, input, MessageId::new()).await,
            Err(AshError::App(AppError::Conflict))
        ));
        runtime.close_inbox(context.message_id).unwrap();
        assert!(matches!(
            runtime
                .promote_input(branch, input, context.message_id)
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        assert_eq!(
            runtime.store.message(input).await.unwrap().input_mode(),
            Some(ash_core::InputMode::Followup)
        );
        runtime.tasks.abort_all();
        runtime.store.close().await.unwrap();
    }
    #[tokio::test(start_paused = true)]
    async fn one_local_input_releases_all_waits_and_late_waits_without_consuming_it() {
        let (_dir, mut runtime, context, child) = inbox_fixture().await;
        let first = register_wait(&mut runtime, context.clone(), child.id).await;
        let mut other = child.clone();
        other.id = SessionId::new();
        other.selected_branch_id = BranchId::new();
        runtime.store.create_session(other.clone()).await.unwrap();
        runtime
            .store
            .send(
                other.selected_branch_id,
                MessageId::new(),
                "other work".into(),
                None,
                None,
            )
            .await
            .unwrap();
        runtime.scheduler.enable(other.id);
        let second = register_wait(
            &mut runtime,
            ToolContext {
                part_id: PartId::new(),
                ..context.clone()
            },
            other.id,
        )
        .await;
        assert_eq!(runtime.agent_waits.len(), 2);
        let branch = runtime.active[&context.session_id].message.branch_id;
        let (input, _) = runtime
            .store
            .send_mode(
                branch,
                MessageId::new(),
                "question body".into(),
                Some(ash_core::MessageRef {
                    session_id: child.id,
                    message_id: MessageId::new(),
                    part_id: Some(PartId::new()),
                }),
                None,
                ash_core::InputMode::Inject,
            )
            .await
            .unwrap();
        runtime.settle_agent_waits().await;
        assert_eq!(
            wait_reason(first.await.unwrap().unwrap()),
            "input_available"
        );
        assert_eq!(
            wait_reason(second.await.unwrap().unwrap()),
            "input_available"
        );
        let late = register_wait(&mut runtime, context, other.id).await;
        assert_eq!(wait_reason(late.await.unwrap().unwrap()), "input_available");
        assert!(runtime.agent_waits.is_empty());
        assert!(runtime.store.message(input.id).await.unwrap().is_pending());
        runtime.store.close().await.unwrap();
    }
    #[tokio::test(start_paused = true)]
    async fn wait_timeout_and_cancellation_do_not_cancel_the_target_or_keep_registrations() {
        let (_dir, mut runtime, context, child) = inbox_fixture().await;
        let timed = register_wait(&mut runtime, context.clone(), child.id).await;
        runtime.agent_waits[0].deadline = Instant::now();
        runtime.settle_agent_waits().await;
        assert_eq!(wait_reason(timed.await.unwrap().unwrap()), "timed_out");
        let abandoned = register_wait(&mut runtime, context.clone(), child.id).await;
        drop(abandoned);
        runtime.settle_agent_waits().await;
        assert!(runtime.agent_waits.is_empty());
        let cancelled = register_wait(&mut runtime, context.clone(), child.id).await;
        context.cancellation.cancel();
        runtime.settle_agent_waits().await;
        assert!(matches!(cancelled.await.unwrap(), Err(AshError::Cancelled)));
        assert!(runtime.agent_waits.is_empty());
        assert_eq!(
            runtime
                .store
                .pending(child.selected_branch_id)
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(runtime.scheduler.is_enabled(&child.id));
        runtime.store.close().await.unwrap();
    }
    #[tokio::test]
    async fn closing_receiving_preserves_reports_and_followups_on_both_sides_of_the_boundary() {
        for task_before_close in [true, false] {
            let (_dir, mut runtime, context, _) = inbox_fixture().await;
            let branch = runtime.active[&context.session_id].message.branch_id;
            let (report, _) = runtime
                .store
                .send_mode(
                    branch,
                    MessageId::new(),
                    "report during final response".into(),
                    None,
                    None,
                    ash_core::InputMode::Inject,
                )
                .await
                .unwrap();
            let task_id = MessageId::new();
            if task_before_close {
                runtime
                    .send_user_input(
                        branch,
                        task_id,
                        "next task".into(),
                        None,
                        ash_core::InputMode::Followup,
                    )
                    .await
                    .unwrap();
            }
            runtime.close_inbox(context.message_id).unwrap();
            if !task_before_close {
                runtime
                    .send_user_input(
                        branch,
                        task_id,
                        "next task".into(),
                        None,
                        ash_core::InputMode::Followup,
                    )
                    .await
                    .unwrap();
            }
            assert!(runtime.scheduler.is_enabled(&context.session_id));
            assert!(runtime.receive_inputs(context.message_id).await.is_err());
            assert!(runtime.active[&context.session_id].reservations.is_empty());
            assert!(runtime.store.message(report.id).await.unwrap().is_pending());
            assert!(runtime.store.message(task_id).await.unwrap().is_pending());
            runtime.store.close().await.unwrap();
        }
    }
    #[tokio::test]
    async fn a_reserved_input_cannot_be_withdrawn_and_only_its_receipt_can_confirm_it() {
        let (_dir, mut runtime, context, _) = inbox_fixture().await;
        let branch = runtime.active[&context.session_id].message.branch_id;
        let id = MessageId::new();
        runtime
            .store
            .send_mode(
                branch,
                id,
                "later input".into(),
                None,
                None,
                ash_core::InputMode::Steer,
            )
            .await
            .unwrap();
        let second = MessageId::new();
        runtime
            .store
            .send_mode(
                branch,
                second,
                "another input".into(),
                None,
                None,
                ash_core::InputMode::Steer,
            )
            .await
            .unwrap();
        let batch = runtime
            .receive_inputs(context.message_id)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            runtime.withdraw(context.session_id, id).await,
            Err(AshError::App(AppError::Busy))
        ));
        let receipt = batch.part();
        let mut partial = receipt.clone();
        partial.body = PartBody::Received {
            input_ids: vec![id],
        };
        runtime.active.get_mut(&context.session_id).unwrap().staged = Some(vec![partial].into());
        let (reply, response) = oneshot::channel();
        runtime
            .commit(CommitRequest {
                message_id: context.message_id,
                part_ids: vec![receipt.id],
                usage: Usage::default(),
                reply,
            })
            .await
            .unwrap();
        assert!(matches!(
            response.await.unwrap(),
            Err(AshError::App(AppError::Conflict))
        ));
        assert_eq!(runtime.active[&context.session_id].reservations.len(), 2);
        assert!(runtime.store.message(id).await.unwrap().is_pending());
        assert!(runtime.store.message(second).await.unwrap().is_pending());
        runtime.active.get_mut(&context.session_id).unwrap().staged =
            Some(vec![receipt.clone()].into());
        let (reply, response) = oneshot::channel();
        runtime
            .commit(CommitRequest {
                message_id: context.message_id,
                part_ids: vec![receipt.id],
                usage: Usage::default(),
                reply,
            })
            .await
            .unwrap();
        response.await.unwrap().unwrap();
        assert!(runtime.active[&context.session_id].reservations.is_empty());
        assert!(
            matches!(runtime.store.message(id).await.unwrap().delivery(), Some(ash_core::Delivery::Consumed { by }) if by.part_id == receipt.id)
        );
        runtime.store.close().await.unwrap();
    }
    #[tokio::test]
    async fn cancelling_a_queued_read_publishes_one_error_and_never_registers_its_range() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let config = Arc::new(AppConfig {
            data_dir: dir.path().into(),
            ..Default::default()
        });
        let (sender, _) = mpsc::channel(1);
        let resources = Arc::new(Resources::new(
            config,
            sender.downgrade(),
            Arc::new(Semaphore::new(1024)),
        ));
        let models = Arc::new(Models::from_config(serde_json::from_value(serde_json::json!({"providers":{"fixture":{"api_key":"fixture","models":{"m":{"protocol":"openai","context_window":200000}}}}})).unwrap()).unwrap());
        let mut runtime = Runtime::new(store, resources, String::new(), models);
        let (mut watcher, mut receiver, _) = Watcher::new();
        watcher.scopes.insert(
            7,
            (
                Scope::Session {
                    session_id: SessionId::new(),
                },
                None,
                crate::HistoryLimit::default(),
            ),
        );
        runtime.watchers.insert(1, watcher);
        runtime
            .queue_read(PendingRead {
                observer: 1,
                registration: 7,
                request_id: "cancelled".into(),
                request: crate::ReadRequest::Communications { before: None },
            })
            .unwrap();
        for _ in 0..2 {
            let (reply, result) = oneshot::channel();
            runtime
                .handle(Command::CancelRead {
                    observer: 1,
                    registration: 7,
                    request_id: "cancelled".into(),
                    reply,
                })
                .await
                .unwrap();
            result.await.unwrap().unwrap();
        }
        assert!(runtime.reads.is_empty());
        assert!(runtime.watchers[&1].ranges.is_empty());
        assert!(matches!(
            receiver.recv().await,
            Some(Observed::Page {
                page: crate::ReadPage::Error {
                    error: crate::ReadError {
                        kind: AppError::ReadCancelled,
                        ..
                    }
                },
                ..
            })
        ));
        assert!(receiver.try_recv().is_err());
        runtime.store.close().await.unwrap();
    }

    #[test]
    fn tool_arguments_do_not_publish_steps_but_execution_phases_do() {
        let mut part = Part::new(PartBody::Tool {
            preview: Default::default(),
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
                    covered_part: None,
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
