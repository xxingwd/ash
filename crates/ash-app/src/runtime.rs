#[cfg(test)]
use crate::AppConfig;
use crate::{
    domain::{BranchAction, BranchPreparation},
    harness::{
        ExecutionEnvironment, ExecutionHistory, ExecutionRole, PreparedExecution, Resources,
    },
    observation::{payload_charge, Observed, ReadRange, Watcher},
    progression::{self, Eligibility, InputCause, Intent},
    storage::{self, Result, Store},
    BranchChange, Change, ModelList, Models, Observer, Project, Scope, Session, SessionView,
    Snapshot,
};
use ash_agent::{
    engine::{self, CommitRequest, Committer, EngineEvent, Events},
    AgentConfig, Profile, BASE_INSTRUCTIONS,
};
use ash_core::{
    AppError, AshError, BranchId, CancellationToken, Input, Item, ItemId, MessageId, MessageResult,
    Part, PartBody, PartId, ProjectId, SessionId, ToolContext, ToolOutput, Turn, TurnCursor,
    TurnId, TurnKind, TurnState, Usage,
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
    Goal(Box<crate::goals::GoalCommand>),
    GoalContinuation(Box<crate::goal_driver::GoalContinuationCommand>),
    Projects {
        reply: Reply<Vec<Project>>,
    },
    RegisteredWorkspace {
        directory: PathBuf,
        reply: Reply<Project>,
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
    CreateConfiguredSession {
        id: SessionId,
        project_id: ProjectId,
        config: AgentConfig,
        workspace: Option<ProjectId>,
        reply: Reply<()>,
    },
    PrepareConfiguredWorkspace {
        id: SessionId,
        project_id: ProjectId,
        config: AgentConfig,
        workspace: ProjectId,
        reply: Reply<Option<Project>>,
    },
    PrepareToolWorkspace {
        context: ToolContext,
        workspace: ProjectId,
        reply: Reply<Option<Project>>,
    },
    Workspace {
        session: SessionId,
        reply: Reply<Project>,
    },
    Session {
        id: SessionId,
        reply: Reply<SessionView>,
    },
    Item {
        id: ItemId,
        reply: Reply<Arc<Item>>,
    },
    Turn {
        id: TurnId,
        reply: Reply<Turn>,
    },
    ConfirmedText {
        turn_id: TurnId,
        item_ids: Vec<ItemId>,
        reply: Reply<Vec<(ItemId, String)>>,
    },
    PublicItem {
        session_id: SessionId,
        item_id: ItemId,
        reply: Reply<crate::ItemDetail>,
    },
    Attachment {
        session_id: SessionId,
        item_id: ItemId,
        content_index: u64,
        reply: Reply<crate::Attachment>,
    },
    DebugTurns {
        session_id: SessionId,
        branch_id: Option<BranchId>,
        before: Option<TurnId>,
        reply: Reply<crate::DebugTurnPage>,
    },
    DebugItems {
        session_id: SessionId,
        branch_id: Option<BranchId>,
        turn_id: TurnId,
        position: crate::ItemPosition,
        reply: Reply<crate::ItemPage>,
    },
    DebugItemDetail {
        session_id: SessionId,
        branch_id: Option<BranchId>,
        item_id: ItemId,
        reply: Reply<crate::ItemDetail>,
    },
    Inputs {
        session_id: SessionId,
        input_ids: Vec<ItemId>,
        reply: Reply<Vec<crate::ItemOverview>>,
    },
    Send {
        branch_id: BranchId,
        item_id: ItemId,
        input: Input,
        in_reply_to: Option<ItemId>,
        mode: ash_core::InputMode,
        reply: Reply<()>,
    },
    PromoteInput {
        branch_id: BranchId,
        item_id: ItemId,
        turn_id: TurnId,
        reply: Reply<()>,
    },
    ReadSession {
        id: SessionId,
        reply: Reply<Snapshot>,
    },
    ExportHistory {
        session_id: SessionId,
        reply: Reply<Vec<(Turn, Vec<Item>)>>,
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
        item_id: ItemId,
        reply: Reply<()>,
    },
    Cancel {
        session_id: SessionId,
        item_id: ItemId,
        reply: Reply<()>,
    },
    CancelTurn {
        session_id: SessionId,
        turn_id: TurnId,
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
    pub temporary_parts: crate::active_parts::ActiveParts,
    pub live_usage: Usage,
    published_usage: Usage,
    confirmed_stats: crate::StatsAccumulator,
    confirmed_output: bool,
    published_output: bool,
    update_pending: bool,
    pub session: Session,
    role: ExecutionRole,
    pub cancellation: CancellationToken,
    pub task_id: tokio::task::Id,
    pub compact_reply: Option<Reply<()>>,
    pub reservations: HashMap<ItemId, Reservation>,
    pub(crate) promoted: HashSet<ItemId>,
    receipt_endpoints: HashMap<PartId, ItemId>,
    receiving: Receiving,
    staged: Option<Arc<[Part]>>,
}
impl ActiveExecution {
    pub(crate) fn stats(&self) -> crate::TurnStats {
        self.confirmed_stats
            .snapshot(crate::StatsCoverage::Complete)
    }
    fn current_step(&self) -> Option<crate::StepPreview> {
        self.temporary_parts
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
    receipt_endpoints: &HashMap<PartId, ItemId>,
) -> Result<(
    storage::transactions::Confirmation,
    HashSet<ItemId>,
    HashMap<PartId, ItemId>,
)> {
    let expected_next_position = confirmed.last().map_or(0, |item| item.position + 1);
    let mut consume = Vec::new();
    let mut seen = HashSet::new();
    let mut endpoints = receipt_endpoints.clone();
    for part in parts {
        if let PartBody::Received { input_ids } = &part.body {
            for id in input_ids {
                let id = ItemId::from(uuid::Uuid::from(*id));
                let reservation = reservations.get(&id).ok_or(AppError::Conflict)?;
                if reservation.part_id != part.id || reservation.input.id != id || !seen.insert(id)
                {
                    return Err(AppError::Conflict.into());
                }
                consume.push(id);
            }
            let last = consume
                .last()
                .copied()
                .filter(|_| !input_ids.is_empty())
                .ok_or(AppError::Conflict)?;
            if endpoints.insert(part.id, last).is_some() {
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
        let body = crate::turn_parts::body(part, |owner, endpoint| {
            let turn_id = TurnId::from(uuid::Uuid::from(owner));
            Ok(match endpoint {
                Some(id) => TurnCursor::ThroughItem {
                    turn_id,
                    item_id: if turn_id == turn.id {
                        endpoints
                            .get(&id)
                            .copied()
                            .unwrap_or_else(|| ItemId::from(uuid::Uuid::from(id)))
                    } else {
                        ItemId::from(uuid::Uuid::from(id))
                    },
                },
                None => TurnCursor::EndOfTurn { turn_id },
            })
        })?;
        if let Some(body) = body {
            let position = output_start
                .checked_add(items.len() as u64)
                .ok_or(AppError::Conflict)?;
            items.push(Item {
                id: ItemId::from(uuid::Uuid::from(part.id)),
                session_id: turn.session_id,
                turn_id: turn.id,
                position,
                body,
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
        endpoints,
    ))
}

/// An input reserved by the ActiveExecution that owns this record.
pub(crate) struct Reservation {
    pub part_id: PartId,
    pub input: Arc<Item>,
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
    pub(crate) goal_drivers: crate::goal_driver::GoalDrivers,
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
            goal_drivers: crate::goal_driver::GoalDrivers::default(),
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
        let result = async {
            if !self.shutting_down {
                for id in self.store.startable_bots().await? {
                    self.scheduler.enable(id);
                }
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
        self.resources.close().await;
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
            // Expiration never waits for a quiet input channel. Only new automatic
            // admission yields to already buffered user/control commands below.
            if self.goal_drivers.expire() {
                self.settle_pending = true;
            }
            if !self.shutting_down && self.scheduler.take_pending() {
                self.dispatch().await?;
            }
            if self.settle_pending {
                self.settle_pending = false;
                self.settle().await?;
            }
            if !self.shutting_down
                && commands.is_empty()
                && controls.is_empty()
                && self.goal_drivers.take_pending()
            {
                self.drive_goals(commands, controls).await?;
                // The driver can revoke its final grant while awaiting the Store.
                // Settle now, before entering select without any remaining timer.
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
                .chain(self.goal_drivers.next_deadline())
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
        self.goal_drivers.wake();
        if matches!(
            &command,
            Command::Session { .. }
                | Command::Sessions { .. }
                | Command::Item { .. }
                | Command::Turn { .. }
                | Command::PublicItem { .. }
                | Command::ConfirmedText { .. }
                | Command::Attachment { .. }
                | Command::Inputs { .. }
                | Command::DebugTurns { .. }
                | Command::DebugItems { .. }
                | Command::DebugItemDetail { .. }
                | Command::ReadSession { .. }
                | Command::ExportHistory { .. }
        ) {
            self.flush_messages();
        }
        match command {
            Command::Collaboration(command) => command.handle(self).await,
            Command::Bot(command) => command.handle(self).await?,
            Command::Goal(command) => command.process(self).await,
            Command::GoalContinuation(command) => command.process(self).await,
            Command::Projects { reply } => {
                let _ = reply.send(self.store.projects().await);
            }
            Command::RegisteredWorkspace { directory, reply } => {
                let _ = reply.send(self.store.registered_workspace(&directory).await);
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
                    if project.archived {
                        self.disarm_project_goals(project.id).await?;
                    }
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
            Command::CreateConfiguredSession {
                id,
                project_id,
                config,
                workspace,
                reply,
            } => {
                let result = self
                    .create_configured_session(id, project_id, config, workspace)
                    .await;
                let _ = reply.send(result);
            }
            Command::PrepareConfiguredWorkspace {
                id,
                project_id,
                config,
                workspace,
                reply,
            } => {
                let result = async {
                    let session = self
                        .session_with_config(id, project_id, None, "root".into(), config)
                        .await?;
                    self.store
                        .prepare_creation_workspace(session, workspace)
                        .await
                }
                .await;
                let _ = reply.send(result);
            }
            Command::PrepareToolWorkspace {
                context,
                workspace,
                reply,
            } => {
                let _ = reply.send(self.prepare_tool_workspace(&context, workspace).await);
            }
            Command::Workspace { session, reply } => {
                let _ = reply.send(self.store.workspace(session).await);
            }
            Command::Session { id, reply } => {
                let _ = reply.send(self.view(id).await);
            }
            Command::Item { id, reply } => {
                let _ = reply.send(self.store.item(id).await);
            }
            Command::Turn { id, reply } => {
                let _ = reply.send(self.store.turn(id).await);
            }
            Command::ConfirmedText {
                turn_id,
                item_ids,
                reply,
            } => {
                let _ = reply.send(self.store.confirmed_text(turn_id, item_ids).await);
            }
            Command::PublicItem {
                session_id,
                item_id,
                reply,
            } => {
                let _ = reply.send(self.item_detail(session_id, item_id).await);
            }
            Command::Attachment {
                session_id,
                item_id,
                content_index,
                reply,
            } => {
                let _ = reply.send(self.attachment(session_id, item_id, content_index).await);
            }
            Command::ReadSession { id, reply } => {
                let _ = reply.send(self.snapshot(Scope::Session { session_id: id }).await);
            }
            Command::ExportHistory { session_id, reply } => {
                let result = async {
                    let session = self.store.session(session_id).await?;
                    self.store.context(session.selected_branch_id, None).await
                }
                .await;
                let _ = reply.send(result);
            }
            Command::CopySession {
                source,
                destination,
                reply,
            } => {
                let result = match self.store.bot_thread_owner(source).await {
                    Ok(None) => self.store.copy_session(source, destination).await,
                    Ok(Some(_)) => Err(AppError::Forbidden.into()),
                    Err(error) => Err(error),
                };
                let result = if result.is_ok() {
                    let session = self.store.session(destination).await?;
                    if self.store.internal_workspace(session.project_id).await? {
                        self.refresh_project_navigation().await?;
                    }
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
            Command::DebugTurns {
                session_id,
                branch_id,
                before,
                reply,
            } => {
                let _ = reply.send(self.store.debug_turns(session_id, branch_id, before).await);
            }
            Command::DebugItems {
                session_id,
                branch_id,
                turn_id,
                position,
                reply,
            } => {
                let _ = reply.send(
                    self.store
                        .debug_items(session_id, branch_id, turn_id, position)
                        .await,
                );
            }
            Command::DebugItemDetail {
                session_id,
                branch_id,
                item_id,
                reply,
            } => {
                let _ = reply.send(
                    self.store
                        .debug_item_detail(session_id, branch_id, item_id)
                        .await,
                );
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
                item_id,
                input,
                in_reply_to,
                mode,
                reply,
            } => {
                let result = self
                    .send_user_input(branch_id, item_id, input, in_reply_to, mode)
                    .await;
                let _ = reply.send(result);
            }
            Command::PromoteInput {
                branch_id,
                item_id,
                turn_id,
                reply,
            } => {
                let result = self.promote_input(branch_id, item_id, turn_id).await;
                let _ = reply.send(result);
            }
            Command::Withdraw {
                session_id,
                item_id,
                reply,
            } => {
                let result = self.withdraw(session_id, item_id).await;
                let _ = reply.send(result);
            }
            Command::Cancel {
                session_id,
                item_id,
                reply,
            } => {
                let result = self.cancel(session_id, item_id).await;
                let _ = reply.send(result);
            }
            Command::CancelTurn {
                session_id,
                turn_id,
                reply,
            } => {
                let result = self.cancel_turn(session_id, turn_id).await;
                let _ = reply.send(result);
            }
            Command::Stop { root_id, reply } => {
                if let Err((error, reply)) = self.stop(root_id, reply).await {
                    let _ = reply.send(Err(error));
                }
            }
            Command::Resume { root_id, reply } => {
                let result = async {
                    self.resume(root_id).await?;
                    self.apply_bot_threads_enabled(root_id, true).await
                }
                .await;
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
                self.resources.refresh_skills();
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
                let owner = context.session_id;
                let authorized = self
                    .authorize_interrupt(&crate::operations::Invocation::Tool(context), target)
                    .await;
                match authorized {
                    Ok(()) => {
                        self.goal_drivers
                            .disarm(owner, crate::GoalDisarmReason::Stop);
                        self.stop_scope(target, Some(reply));
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
        }
        Ok(())
    }
    async fn refresh_project_navigation(&self) -> Result<()> {
        let snapshot = self.snapshot(Scope::Projects).await?;
        for watcher in self.watchers.values() {
            for (registration, (scope, _, _)) in &watcher.scopes {
                if *scope == Scope::Projects {
                    let _ = watcher.send(Observed::Snapshot {
                        registration: *registration,
                        snapshot: snapshot.clone(),
                        budget: None,
                    });
                }
            }
        }
        Ok(())
    }

    pub async fn view(&self, id: SessionId) -> Result<SessionView> {
        self.session_view(self.store.session(id).await?).await
    }
    pub(crate) async fn session_view(&self, session: Session) -> Result<SessionView> {
        let id = session.id;
        let active = self.active.get(&id);
        let active_turn_id = active.map(|v| v.turn.id);
        let active_started_at = active.and_then(|v| match &v.turn.state {
            ash_core::TurnState::Running { started_at, .. }
            | ash_core::TurnState::Finished { started_at, .. } => Some(started_at.clone()),
            _ => None,
        });
        let stopping = self.is_stopping(&session);
        let current_step = match active {
            Some(active) => active.current_step(),
            None => self.store.head_preview(id).await?,
        };
        let mut total_usage = self.store.usage(id).await?;
        if let Some(active) = active {
            if let ash_core::TurnState::Running { usage: durable, .. } = &active.turn.state {
                total_usage = total_usage.saturating_add(Usage {
                    input_tokens: active
                        .live_usage
                        .input_tokens
                        .saturating_sub(durable.input_tokens),
                    output_tokens: active
                        .live_usage
                        .output_tokens
                        .saturating_sub(durable.output_tokens),
                    generation_ms: active
                        .live_usage
                        .generation_ms
                        .saturating_sub(durable.generation_ms),
                });
            }
        }
        Ok(SessionView {
            workspace_id: self.store.workspace_id(id).await?,
            session,
            active_turn_id,
            active_started_at,
            last_result: self.store.last_result(id).await?,
            queued: self.store.queued_count(id).await?,
            dispatch_enabled: self.scheduler.is_enabled(&id),
            bot_enabled: self.store.bot_enabled(id).await?,
            stopping,
            usage: total_usage,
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
            result.push(self.session_view(session).await?);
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
    async fn create_configured_session(
        &mut self,
        id: SessionId,
        project_id: ProjectId,
        config: AgentConfig,
        workspace: Option<ProjectId>,
    ) -> Result<()> {
        let session = self
            .session_with_config(id, project_id, None, "root".into(), config)
            .await?;
        self.store
            .create_session_with_workspace(session, workspace)
            .await?;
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
        self.session_with_config(id, project_id, parent, name, config)
            .await
    }

    async fn session_with_config(
        &self,
        id: SessionId,
        project_id: ProjectId,
        parent: Option<SessionId>,
        name: String,
        config: AgentConfig,
    ) -> Result<Session> {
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
        item_id: ItemId,
        input: Input,
        in_reply_to: Option<ItemId>,
        mode: ash_core::InputMode,
    ) -> Result<()> {
        input.validate()?;
        let branch = self.store.branch(branch_id).await?;
        let session = self.store.session(branch.session_id).await?;
        if self
            .store
            .bot_thread_owner(session.root_id)
            .await?
            .is_some()
        {
            return Err(AppError::Forbidden.into());
        }
        let existing = self.store.item_exists(item_id).await?;
        if self.is_stopping(&session) && !existing {
            return Err(AppError::Busy.into());
        }
        if mode != ash_core::InputMode::Inject
            && !existing
            && !self
                .store
                .bot_workspace_allowed(session.root_id, self.store.workspace(session.id).await?.id)
                .await?
        {
            return Err(AppError::Forbidden.into());
        }
        let reply_to = if let Some(id) = in_reply_to {
            let item = self.store.item(id).await?;
            Some(ash_core::Reference::Item {
                target: ash_core::ItemRef {
                    session_id: item.session_id,
                    item_id: item.id,
                    content_index: None,
                },
            })
        } else {
            None
        };
        let (item, fresh) = self
            .store
            .send_mode(branch_id, item_id, input, None, reply_to, mode)
            .await?;
        if fresh {
            tracing::debug!(target: "ash_app::execution", phase = "queued", session_id = %session.id, %branch_id, turn_id = %item.turn_id, %item_id);
            self.request_progression(&session, InputCause::User(mode))
                .await?;
            self.publish(
                Change::QueueChanged {
                    session_id: session.id,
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
        item_id: ItemId,
        turn_id: TurnId,
    ) -> Result<()> {
        let branch = self.store.branch(branch_id).await?;
        let active = self
            .active
            .get(&branch.session_id)
            .ok_or(AppError::Conflict)?;
        if active.turn.id != turn_id
            || active.turn.branch_id != branch_id
            || active.receiving != Receiving::Open
            || active.cancellation.is_cancelled()
            || self.is_stopping(&active.session)
            || active.reservations.contains_key(&item_id)
        {
            return Err(AppError::Conflict.into());
        }
        if branch.head != Some(ash_core::TurnHead::Running { turn_id }) {
            return Err(AppError::Conflict.into());
        }
        let item = self.store.item(item_id).await?;
        let owner = self.store.turn(item.turn_id).await?;
        if owner.branch_id != branch_id
            || owner.state
                != (ash_core::TurnState::Pending {
                    first_item: item_id,
                })
            || !matches!(
                &item.body,
                ash_core::ItemBody::Message {
                    source: ash_core::MessageSource::User,
                    submission: Some(ash_core::Submission {
                        original_mode: ash_core::InputMode::Followup,
                        ..
                    }),
                    ..
                }
            )
        {
            return Err(AppError::Conflict.into());
        }
        self.active
            .get_mut(&branch.session_id)
            .ok_or(AppError::Conflict)?
            .promoted
            .insert(item_id);
        self.settle_pending = true;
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
    pub(crate) async fn resolve_model(
        &mut self,
        mut session: Session,
        is_bot: bool,
    ) -> Result<Session> {
        let desired = if is_bot {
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
    pub(crate) fn at_capacity(&self) -> bool {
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
            let stopping = self.is_stopping(&session);
            let bot = if stopping {
                None
            } else {
                self.store.bot_enabled(id).await?
            };
            let eligibility = Eligibility {
                bot_enabled: bot,
                paused: self.scheduler.is_paused(&id),
                stopping,
            };
            if !eligibility.dispatchable() {
                self.scheduler.pause(id);
                continue;
            }
            let role = match bot {
                Some(_) => ExecutionRole::Bot,
                None => ExecutionRole::Ordinary,
            };
            let workspace = self.store.workspace(id).await?;
            if !self
                .store
                .bot_workspace_allowed(session.root_id, workspace.id)
                .await?
            {
                self.scheduler.pause(id);
                continue;
            }
            let session = self.resolve_model(session, role.is_bot()).await?;
            let Some((input, turn)) = self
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
            tracing::debug!(target: "ash_app::execution", phase = "admitted", session_id = %id, branch_id = %turn.branch_id, turn_id = %turn.id, item_id = %input.id);
            // The claim transaction is already durable. This pause exists only so a
            // fault-injection subprocess can be killed before the turn task is spawned.
            Self::pause_after_claim().await;
            self.start(
                &session,
                &turn,
                vec![input.as_ref().clone()],
                ExecutionEnvironment { workspace, role },
                None,
            );
            self.publish_started_turn(&session, &turn);
            self.publish_input_item(&session, &input)?;
            self.publish(Change::QueueChanged { session_id: id }, Some(&session));
            self.publish(
                Change::Branch {
                    branch: (&self.store.branch(session.selected_branch_id).await?).into(),
                },
                Some(&session),
            );
            self.publish_session(id).await?;
        }
        Ok(())
    }
    pub(crate) fn start(
        &mut self,
        session: &Session,
        turn: &Turn,
        confirmed: Vec<Item>,
        environment: ExecutionEnvironment,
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
        let history = ExecutionHistory {
            branch_id: turn.branch_id,
            current,
        };
        let session_id = turn.session_id;
        let message_id = MessageId::from(uuid::Uuid::from(turn.id));
        let resources = self.resources.clone();
        let models = self.models.clone();
        let store = self.store.clone();
        let events = self.events.clone();
        let limits = self.limits.clone();
        let cancellation = CancellationToken::new();
        let cancel = cancellation.clone();
        let saved = session.clone();
        let role = environment.role;
        let mut confirmed_stats = crate::StatsAccumulator::new(
            environment.workspace.id,
            &environment.workspace.directory,
        );
        let handle = self.tasks.spawn(async move {
            let committer = Committer::new(message_id, events.clone());
            let setup = resources.prepare_execution(&store, saved, environment, &models, history);
            let setup = tokio::select! {
                result = setup => result,
                _ = cancel.cancelled() => Err(AshError::Cancelled),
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
                            events: Events::new(message_id, route, events).with_inbox(),
                            cancellation: cancel,
                            limits,
                        },
                    )
                    .await
                }
                Ok(_) | Err(AshError::Cancelled) => {
                    committer.finish(MessageResult::Cancelled, durable_usage)
                }
                Err(error) => {
                    committer.finish(MessageResult::Failed(error.to_string()), durable_usage)
                }
            }
        });
        let mut temporary_parts = crate::active_parts::ActiveParts::default();
        temporary_parts.start_position = confirmed.last().map_or(0, |item| item.position + 1);
        for item in &confirmed {
            confirmed_stats.confirmed_item(item);
        }
        let confirmed_output = confirmed.iter().any(item_has_output);
        self.active.insert(
            session.id,
            ActiveExecution {
                live_usage: durable_usage,
                published_usage: durable_usage,
                confirmed_stats,
                confirmed_output,
                published_output: confirmed_output,
                update_pending: false,
                turn: turn.clone(),
                confirmed,
                temporary_parts,
                session: session.clone(),
                role,
                cancellation,
                task_id: handle.id(),
                compact_reply,
                reservations: HashMap::new(),
                promoted: HashSet::new(),
                receipt_endpoints: HashMap::new(),
                receiving: Receiving::Open,
                staged: None,
            },
        );
    }
    fn close_inbox(&mut self, message_id: MessageId) -> Result<()> {
        let active = self
            .active
            .values_mut()
            .find(|active| active.turn.id == TurnId::from(uuid::Uuid::from(message_id)))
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
            .find(|a| a.turn.id == TurnId::from(uuid::Uuid::from(message_id)))
            .ok_or(AppError::Conflict)?;
        if active.receiving != Receiving::Open
            || active.cancellation.is_cancelled()
            || self.is_stopping(&active.session)
            || !active.reservations.is_empty()
        {
            return Err(AppError::Conflict.into());
        }
        let session_id = active.session.id;
        let branch_id = active.turn.branch_id;
        let promoted = active.promoted.clone();
        let mut items = self.store.inbox(branch_id).await?;
        for id in &promoted {
            if !items.iter().any(|item| item.id == *id) {
                items.push(self.store.item(*id).await.map_err(|error| match error {
                    AshError::App(AppError::NotFound) => AshError::App(AppError::Conflict),
                    other => other,
                })?);
            }
        }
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
        if ordered.is_empty() {
            return Ok(None);
        }
        let active = self.active.get_mut(&session_id).ok_or(AppError::Conflict)?;
        let part_id = PartId::new();
        let mut inputs = Vec::with_capacity(ordered.len());
        for (_, item, input) in ordered {
            inputs.push(engine::InboxInput {
                id: MessageId::from(uuid::Uuid::from(item.id)),
                content: Arc::new(input),
            });
            if active
                .reservations
                .insert(
                    item.id,
                    Reservation {
                        part_id,
                        input: item,
                    },
                )
                .is_some()
            {
                return Err(AppError::Conflict.into());
            }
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
        self.store
            .input_available(
                active.turn.branch_id,
                active.turn.id,
                active.promoted.clone(),
                active.reservations.keys().copied().collect(),
            )
            .await
    }
    async fn accept_initial(&mut self, message_id: MessageId) -> Result<()> {
        let turn_id = TurnId::from(uuid::Uuid::from(message_id));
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
        let observed = |id: MessageId| {
            self.watchers
                .values()
                .any(|watcher| watcher.active.contains(&TurnId::from(uuid::Uuid::from(id))))
        };
        let message_id = match &event {
            EngineEvent::Commit(request) => request.message_id,
            EngineEvent::AcceptInput { message_id, .. }
            | EngineEvent::Inbox { message_id, .. }
            | EngineEvent::CloseInbox { message_id, .. }
            | EngineEvent::Stage { message_id, .. }
            | EngineEvent::Inspect { message_id, .. }
            | EngineEvent::Change { message_id, .. }
            | EngineEvent::Tool { message_id, .. } => *message_id,
        };
        let observed = observed(message_id);
        let changed_session =
            match event {
                EngineEvent::AcceptInput { message_id, reply } => {
                    let result = self.accept_initial(message_id).await;
                    let _ = reply.send(result);
                    return Ok(());
                }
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
                    let Some(active) = self.active.values_mut().find(|active| {
                        active.turn.id == TurnId::from(uuid::Uuid::from(message_id))
                    }) else {
                        return Ok(());
                    };
                    if parts.iter().any(|part| {
                        active.confirmed.iter().any(|confirmed| {
                            confirmed.id == ItemId::from(uuid::Uuid::from(part.id))
                        })
                    }) {
                        return Err(AppError::Conflict.into());
                    }
                    active.temporary_parts.stage(&parts, observed)?;
                    active.staged = Some(parts);
                    active.update_pending = true;
                    None
                }
                EngineEvent::Inspect { message_id, reply } => {
                    let result = self
                        .active
                        .values()
                        .find(|active| active.turn.id == TurnId::from(uuid::Uuid::from(message_id)))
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
                        .find(|a| a.turn.id == TurnId::from(uuid::Uuid::from(message_id)))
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
                    active.update_pending = true;
                    changed.then_some(active.session.id)
                }
                EngineEvent::Tool { message_id, part } => {
                    let Some(active) = self
                        .active
                        .values_mut()
                        .find(|a| a.turn.id == TurnId::from(uuid::Uuid::from(message_id)))
                    else {
                        return Ok(());
                    };
                    let old = active.current_step();
                    active.temporary_parts.put(*part, observed)?;
                    let current = active.current_step();
                    let changed = activity_changed(old.as_ref(), current.as_ref());
                    active.update_pending = true;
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
        let turn_id = TurnId::from(uuid::Uuid::from(request.message_id));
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
            || !request.usage.covers(active.live_usage)
        {
            let _ = request.reply.send(Err(AppError::Conflict.into()));
            return Ok(());
        }
        let (batch, promoted, endpoints) = match confirmation_batch(
            &active.turn,
            &active.confirmed,
            &parts,
            request.usage,
            &active.reservations,
            &active.promoted,
            &active.receipt_endpoints,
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
                let mut budget = crate::PAGE_BYTES;
                let updates: Vec<_> = confirmed
                    .iter()
                    .filter(|item| changed.contains(&item.id))
                    .filter_map(|item| {
                        crate::ItemOverview::new(
                            item,
                            crate::ItemDurability::Confirmed,
                            &mut budget,
                        )
                    })
                    .collect();
                let timeline_after = updates
                    .iter()
                    .filter_map(crate::storage::timeline::from_live)
                    .collect::<Vec<_>>();
                let timeline_changed = timeline_before != timeline_after;
                let mut output_change = None;
                let mut stats_change = None;
                if let Some(active) = self.active.get_mut(&session.id) {
                    for id in &consumed {
                        active.reservations.remove(id);
                        active.promoted.remove(id);
                    }
                    active.turn = turn.clone();
                    active.receipt_endpoints = endpoints;
                    let previous_stats = active.stats();
                    // Confirmation appends immutable Items; temporary parts never enter this tally.
                    for item in confirmed.iter().skip(active.confirmed.len()) {
                        active.confirmed_output |= item_has_output(item);
                        active.confirmed_stats.confirmed_item(item);
                    }
                    let stats = active.stats();
                    stats_change = (stats != previous_stats).then_some(stats);
                    active.confirmed = confirmed;
                    active.temporary_parts.discard_confirmed();
                    if active.published_output != active.confirmed_output {
                        active.published_output = active.confirmed_output;
                        output_change = Some(active.confirmed_output);
                    }
                    active.temporary_parts.start_position =
                        active.confirmed.last().map_or(0, |item| item.position + 1);
                    active.live_usage = request.usage;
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
                for item in updates {
                    self.publish(
                        Change::ItemUpdate {
                            update: crate::ItemUpdate {
                                session_id: session.id,
                                turn_id,
                                item,
                            },
                        },
                        Some(&session),
                    );
                }
                for item_id in changed
                    .iter()
                    .copied()
                    .filter(|id| {
                        self.watchers
                            .values()
                            .any(|watcher| watcher.wants_detail(*id))
                    })
                    .collect::<Vec<_>>()
                {
                    match self.store.item_detail(session.id, item_id).await {
                        Ok(detail) => self.publish(
                            Change::ItemDetailUpdate {
                                session_id: session.id,
                                turn_id,
                                item_id,
                                operation: crate::ItemDetailOperation::Replace {
                                    detail: Box::new(detail),
                                },
                            },
                            Some(&session),
                        ),
                        Err(AshError::App(reason @ AppError::ItemTooLarge { .. })) => {
                            self.watchers.retain(|_, watcher| {
                                if watcher.wants_detail(item_id) {
                                    watcher.close(reason);
                                    false
                                } else {
                                    true
                                }
                            });
                        }
                        Err(_) => {
                            tracing::error!(session_id = %session.id, %turn_id, %item_id, "cannot publish confirmed item detail")
                        }
                    }
                }
                self.publish(
                    Change::TurnUpdate {
                        update: crate::TurnUpdate {
                            session_id: session.id,
                            turn_id,
                            state: Some(turn.state),
                            has_output: output_change,
                            stats: stats_change,
                            copy_item_id: None,
                        },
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
                self.scheduler.wake();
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
        self.goal_drivers.wake();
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
                        message_id: MessageId::from(uuid::Uuid::from(active.turn.id)),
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
        let turn_id = TurnId::from(uuid::Uuid::from(outcome.message_id));
        let id = self
            .active
            .iter()
            .find(|(_, a)| a.task_id == task_id && a.turn.id == turn_id)
            .map(|(id, _)| *id)
            .ok_or(AppError::Conflict)?;
        let live = self.active[&id].live_usage;
        let usage = Usage {
            input_tokens: outcome.usage.input_tokens.max(live.input_tokens),
            output_tokens: outcome.usage.output_tokens.max(live.output_tokens),
            generation_ms: outcome.usage.generation_ms.max(live.generation_ms),
        };
        let result = match outcome.result {
            MessageResult::Yielded => ash_core::TurnResult::Yielded,
            MessageResult::Stopped(reason) => ash_core::TurnResult::Stopped(reason),
            MessageResult::Cancelled => ash_core::TurnResult::Cancelled,
            MessageResult::Interrupted => ash_core::TurnResult::Interrupted,
            MessageResult::Truncated => ash_core::TurnResult::Truncated,
            MessageResult::Failed(error) => ash_core::TurnResult::Failed(error),
            MessageResult::Preserved => {
                ash_core::TurnResult::Failed("engine returned a non-execution result".into())
            }
        };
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
        let mut active = self.active.remove(&id).ok_or(AppError::Conflict)?;
        self.goal_round_finished(&turn).await?;
        if progression::pause_after_completion(&result, active.role.is_bot()) {
            self.scheduler.pause(id);
        }
        active.temporary_parts.clear(true);
        for change in active.temporary_parts.take_changes(turn_id) {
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
        self.publish(
            Change::TurnUpdate {
                update: crate::TurnUpdate {
                    session_id: id,
                    turn_id,
                    state: Some(turn.state.clone()),
                    has_output: (active.published_output != active.confirmed_output)
                        .then_some(active.confirmed_output),
                    stats: Some(active.stats()),
                    copy_item_id: crate::confirmed_copy_item(&active.confirmed),
                },
            },
            Some(&active.session),
        );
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
            let result = match result {
                ash_core::TurnResult::Failed(error) => Err(AshError::Config(error.into())),
                ash_core::TurnResult::Cancelled => Err(AshError::Cancelled),
                _ => Ok(()),
            };
            let _ = reply.send(result);
        }
        self.scheduler.wake();
        Ok(())
    }
    fn schedule_update(&mut self) {
        if self.next_message_update.is_none()
            && self.active.values().any(|active| active.update_pending)
        {
            self.next_message_update = Some(Instant::now() + Duration::from_millis(50));
        }
    }
    fn materialize_temporary(
        active: Option<&ActiveExecution>,
        turn_id: TurnId,
        slots: Vec<crate::storage::turn_reads::SelectedItem>,
    ) -> Result<Vec<crate::ItemOverview>> {
        use crate::storage::turn_reads::SelectedItem;
        let wanted = slots
            .iter()
            .filter_map(|slot| match slot {
                SelectedItem::Temporary(cursor) => Some(cursor.item_id),
                _ => None,
            })
            .collect::<HashSet<_>>();
        let mut views = active
            .filter(|active| active.turn.id == turn_id)
            .map(|active| {
                active
                    .temporary_parts
                    .views_for(turn_id, &wanted)
                    .into_iter()
                    .map(|item| (item.id, item))
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default();
        let mut remaining = crate::PAGE_BYTES;
        let count = slots.len();
        slots
            .into_iter()
            .enumerate()
            .map(|(index, slot)| {
                let mut item = match slot {
                    SelectedItem::Stored(item) => *item,
                    SelectedItem::Temporary(cursor) => views
                        .remove(&cursor.item_id)
                        .filter(|item| item.position == cursor.position)
                        .ok_or(AppError::Conflict)?,
                };
                let allotted = (remaining / (count - index)).min(crate::MESSAGE_TEXT_BYTES);
                let mut allocation = allotted;
                if let crate::ItemPreview::Message {
                    content,
                    has_detail,
                    ..
                } = &mut item.body
                {
                    for entry in content {
                        if let crate::MessageContentView::Text { text, truncated } = entry {
                            if text.len() > allocation {
                                let mut end = allocation;
                                while !text.is_char_boundary(end) {
                                    end -= 1;
                                }
                                text.truncate(end);
                                *truncated = true;
                                *has_detail = true;
                            }
                            allocation -= text.len();
                        }
                    }
                }
                remaining -= allotted - allocation;
                Ok(item)
            })
            .collect()
    }
    fn materialize_timeline(
        active: Option<&ActiveExecution>,
        turn_id: TurnId,
        page: crate::storage::timeline::SelectedTimeline,
    ) -> Result<crate::ReadPage> {
        use crate::storage::timeline::SelectedRow;
        let mut slots = Vec::new();
        let mut groups = Vec::new();
        for row in page.rows {
            match row {
                SelectedRow::Item(item) => {
                    slots.push(item);
                    groups.push(None);
                }
                SelectedRow::Group {
                    start,
                    end,
                    item_count,
                    stats,
                    active,
                    failed,
                } => groups.push(Some(crate::TimelineRow::Group {
                    start,
                    end,
                    item_count,
                    stats,
                    active,
                    failed,
                })),
            }
        }
        let mut items = Self::materialize_temporary(active, turn_id, slots)?.into_iter();
        let rows = groups
            .into_iter()
            .map(|group| match group {
                Some(row) => Ok(row),
                None => Ok(crate::TimelineRow::Item {
                    item: items.next().ok_or(AppError::Conflict)?,
                }),
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(crate::ReadPage::Timeline {
            page: crate::TimelinePage {
                range: page.range,
                rows,
            },
        })
    }
    fn temporary_identities(facts: &[crate::storage::timeline::Fact]) -> Vec<crate::ItemCursor> {
        facts.iter().map(|fact| fact.cursor).collect()
    }
    fn overlay_history(page: &mut crate::TurnHistoryPage, active: &ActiveExecution) {
        let Some(view) = page.turns.iter_mut().find(|view| view.id == active.turn.id) else {
            return;
        };
        if view
            .stats
            .as_ref()
            .is_some_and(|stats| stats.coverage == crate::StatsCoverage::Loaded)
        {
            return;
        }
        let mut turn = active.turn.clone();
        if let ash_core::TurnState::Running { usage, .. } = &mut turn.state {
            *usage = active.live_usage;
        }
        let view = Arc::make_mut(view);
        view.state = turn.state;
        view.has_output = active.confirmed_output || active.temporary_parts.has_output();
        if let Some(part) = active.temporary_parts.parts.iter().rev().find(|part| {
            !part.body.is_internal() && !matches!(part.body, PartBody::Received { .. })
        }) {
            page.range.messages_complete = false;
            page.items.retain(|item| {
                item.turn_id != turn.id
                    || (item.position == 0
                        && matches!(
                            &item.body,
                            crate::ItemPreview::Message {
                                submission: Some(_),
                                ..
                            }
                        ))
            });
            if matches!(part.body, PartBody::Text { .. } | PartBody::Image { .. }) {
                if let Some(item) = active.temporary_parts.view(part, turn.id) {
                    page.items.push(item);
                }
            }
        }
        let max = crate::PAGE_BYTES / 1024;
        if page.items.len() > max {
            page.range.messages_complete = false;
            page.items.drain(..page.items.len() - max);
        }
        let per_item = (crate::PAGE_BYTES / page.items.len().max(1)).min(crate::MESSAGE_TEXT_BYTES);
        for item in &mut page.items {
            if let crate::ItemPreview::Message {
                content,
                has_detail,
                ..
            } = &mut item.body
            {
                let mut remaining = per_item;
                for content in content {
                    if let crate::MessageContentView::Text { text, truncated } = content {
                        if text.len() > remaining {
                            let mut end = remaining;
                            while !text.is_char_boundary(end) {
                                end -= 1;
                            }
                            text.truncate(end);
                            *truncated = true;
                            *has_detail = true;
                        }
                        remaining = remaining.saturating_sub(text.len());
                    }
                }
            }
        }
    }
    fn flush_messages(&mut self) {
        self.next_message_update = None;
        let timeline_turns = self
            .watchers
            .values()
            .flat_map(|watcher| watcher.ranges.values())
            .flat_map(|ranges| ranges.values())
            .filter_map(|range| match range {
                ReadRange::Timeline { turn_id, .. } => Some(*turn_id),
                _ => None,
            })
            .collect::<HashSet<_>>();
        let mut publications = Vec::new();
        let mut oversized = HashSet::new();
        for active in self.active.values_mut() {
            if !std::mem::take(&mut active.update_pending) {
                continue;
            }
            let turn_id = active.turn.id;
            let session = active.session.clone();
            if timeline_turns.contains(&turn_id) && active.temporary_parts.timeline_changed(turn_id)
            {
                publications.push((
                    Change::TimelineChanged {
                        session_id: session.id,
                        turn_id,
                    },
                    session.clone(),
                ));
            }
            for change in active.temporary_parts.take_changes(turn_id) {
                let change = match change {
                    crate::active_parts::ActiveChange::Upsert(item) => Change::ItemUpdate {
                        update: crate::ItemUpdate {
                            session_id: session.id,
                            turn_id,
                            item: *item,
                        },
                    },
                    crate::active_parts::ActiveChange::Remove(item_ids) => Change::ItemsRemoved {
                        session_id: session.id,
                        turn_id,
                        item_ids,
                    },
                    crate::active_parts::ActiveChange::RefreshDetail { item_id } => {
                        if !self
                            .watchers
                            .values()
                            .any(|watcher| watcher.wants_detail(item_id))
                        {
                            continue;
                        }
                        match Self::active_detail(active, item_id) {
                            Ok(Some(detail)) => Change::ItemDetailUpdate {
                                session_id: session.id,
                                turn_id,
                                item_id,
                                operation: crate::ItemDetailOperation::Replace {
                                    detail: Box::new(detail),
                                },
                            },
                            Ok(None) => continue,
                            Err(AshError::App(AppError::ItemTooLarge { .. })) => {
                                oversized.insert(item_id);
                                continue;
                            }
                            Err(_) => {
                                tracing::error!(session_id = %session.id, %turn_id, %item_id, "cannot project active item detail");
                                continue;
                            }
                        }
                    }
                    crate::active_parts::ActiveChange::Detail { item_id, operation } => {
                        Change::ItemDetailUpdate {
                            session_id: session.id,
                            turn_id,
                            item_id,
                            operation,
                        }
                    }
                };
                publications.push((change, session.clone()));
            }
            let output = active.confirmed_output || active.temporary_parts.has_output();
            let changed_output = (active.published_output != output).then_some(output);
            let state = if active.published_usage != active.live_usage {
                active.published_usage = active.live_usage;
                let mut state = active.turn.state.clone();
                if let ash_core::TurnState::Running { usage, .. } = &mut state {
                    *usage = active.live_usage;
                }
                Some(state)
            } else {
                None
            };
            if changed_output.is_some() || state.is_some() {
                active.published_output = output;
                publications.push((
                    Change::TurnUpdate {
                        update: crate::TurnUpdate {
                            session_id: session.id,
                            turn_id,
                            state,
                            has_output: changed_output,
                            stats: None,
                            copy_item_id: None,
                        },
                    },
                    session,
                ));
            }
        }
        if !oversized.is_empty() {
            self.watchers.retain(|_, watcher| {
                if let Some(item_id) = oversized.iter().find(|id| watcher.wants_detail(**id)) {
                    watcher.close(AppError::ItemTooLarge { item_id: *item_id });
                    false
                } else {
                    true
                }
            });
        }
        for (change, session) in publications {
            self.publish(change, Some(&session));
        }
    }
    pub fn publish(&mut self, change: Change, session: Option<&Session>) {
        let change = Arc::new(change);
        let mut charge = None;
        self.watchers.retain(|_, watcher| {
            if watcher.sender.is_closed() { return false; }
            if let Change::TurnBaseline { turn, .. } = change.as_ref() {
                if turn.is_running() && watcher.scopes.values().any(|(scope, _, _)|
                    matches!(scope, Scope::Session { session_id } if *session_id == turn.session_id)) {
                    watcher.active.insert(turn.id);
                }
            }
            let registrations = watcher.matching(&change, session.map(|s| s.project_id), session.map(|s| s.id), session.map(|s| s.root_id));
            if registrations.is_empty() { return true; }
            if let Change::TurnBaseline { range_id, turn } = change.as_ref() {
                for registration in &registrations {
                    let ranges = watcher.ranges.entry(*registration).or_default();
                    if ranges.len() >= 128 && !ranges.contains_key(range_id) {
                        watcher.close(AppError::Overloaded);
                        return false;
                    }
                    ranges.insert(range_id.clone(), ReadRange::Turns(HashSet::from([turn.id])));
                }
            }
            if let Change::TurnUpdate { update } = change.as_ref() {
                if matches!(update.state, Some(ash_core::TurnState::Finished { .. })) { watcher.active.remove(&update.turn_id); }
            }
            charge.get_or_insert_with(|| payload_charge(change.as_ref())).as_ref().is_ok_and(|&charge| {
                watcher.send_charged(Observed::Change { registrations, change: change.clone(), budget: None }, charge).is_ok()
            })
        });
    }
    pub async fn publish_session(&mut self, id: SessionId) -> Result<()> {
        let session = self.store.session(id).await?;
        if !self
            .watchers
            .values()
            .any(|watcher| watcher.observes_session(&session))
        {
            return Ok(());
        }
        let view = self.session_view(session.clone()).await?;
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
                ReadRange::Turns(range.turn_ids.iter().copied().collect()),
            );
        }
        if let Some(range_id) = &snapshot.queue_range_id {
            let ids = snapshot
                .turns
                .iter()
                .filter(|turn| matches!(turn.state, ash_core::TurnState::Pending { .. }))
                .map(|turn| turn.id)
                .collect();
            ranges.insert(range_id.clone(), ReadRange::Turns(ids));
        }
        watcher.ranges.insert(registration, ranges);
        watcher.active.extend(
            snapshot
                .turns
                .iter()
                .filter(|turn| turn.is_running())
                .map(|turn| turn.id),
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
            watcher.active.retain(|id| watcher.ranges.values().any(|ranges| ranges.values().any(|range| range.contains(id)))
                || self.active.values().any(|active| active.turn.id == *id && watcher.scopes.values().any(|(scope, _, _)| matches!(scope, Scope::Session { session_id } if *session_id == active.session.id))));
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
    fn active_detail(
        active: &ActiveExecution,
        item_id: ItemId,
    ) -> Result<Option<crate::ItemDetail>> {
        let Some(part) = active
            .temporary_parts
            .parts
            .iter()
            .find(|part| ItemId::from(uuid::Uuid::from(part.id)) == item_id)
        else {
            return Ok(None);
        };
        if let Some(detail) = active.temporary_parts.detail(part, active.turn.id)? {
            return Ok(Some(detail));
        }
        if let PartBody::Summary {
            progress:
                ash_core::SummaryProgress::Finished {
                    covered_through,
                    covered_part: Some(endpoint),
                    ..
                },
        } = &part.body
        {
            if TurnId::from(uuid::Uuid::from(*covered_through)) == active.turn.id
                && !active.receipt_endpoints.contains_key(endpoint)
                && active.temporary_parts.parts.iter().any(|part| {
                    part.id == *endpoint && matches!(part.body, PartBody::Received { .. })
                })
            {
                return Ok(None);
            }
        }
        let body = crate::turn_parts::body(part, |owner, endpoint| {
            let turn_id = TurnId::from(uuid::Uuid::from(owner));
            Ok(match endpoint {
                None => TurnCursor::EndOfTurn { turn_id },
                Some(id) => TurnCursor::ThroughItem {
                    turn_id,
                    item_id: if turn_id == active.turn.id {
                        active
                            .receipt_endpoints
                            .get(&id)
                            .copied()
                            .unwrap_or_else(|| ItemId::from(uuid::Uuid::from(id)))
                    } else {
                        ItemId::from(uuid::Uuid::from(id))
                    },
                },
            })
        })?;
        if let Some(ash_core::ItemBody::Summary { progress }) = body {
            let overview = active
                .temporary_parts
                .view(part, active.turn.id)
                .ok_or(AppError::NotFound)?;
            let detail = crate::ItemDetail {
                id: item_id,
                turn_id: active.turn.id,
                position: overview.position,
                durability: crate::ItemDurability::Temporary,
                body: crate::ItemDetailBody::Summary { progress },
            };
            crate::storage::check_detail_size(&detail)?;
            return Ok(Some(detail));
        }
        Ok(None)
    }
    async fn item_detail(
        &self,
        session_id: SessionId,
        item_id: ItemId,
    ) -> Result<crate::ItemDetail> {
        if let Some(active) = self.active.get(&session_id) {
            if let Some(detail) = Self::active_detail(active, item_id)? {
                return Ok(detail);
            }
        }
        self.store.item_detail(session_id, item_id).await
    }
    async fn attachment(
        &self,
        session_id: SessionId,
        item_id: ItemId,
        content_index: u64,
    ) -> Result<crate::Attachment> {
        if let Some(active) = self.active.get(&session_id) {
            if let Some(part) = active
                .temporary_parts
                .parts
                .iter()
                .find(|part| ItemId::from(uuid::Uuid::from(part.id)) == item_id)
            {
                let image = match &part.body {
                    PartBody::Image {
                        media_type, data, ..
                    } if content_index == 0 => Some((media_type, data)),
                    PartBody::Tool {
                        progress:
                            ash_core::ToolProgress::Finished {
                                result: Ok(output), ..
                            },
                        ..
                    } => {
                        match usize::try_from(content_index)
                            .ok()
                            .and_then(|index| output.attachments.get(index))
                        {
                            Some(ash_core::Content::Image { media_type, data }) => {
                                Some((media_type, data))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                }
                .ok_or(AppError::NotFound)?;
                return Ok(crate::Attachment {
                    media_type: image.0.clone(),
                    data: image.1.clone(),
                });
            }
        }
        self.store
            .attachment(session_id, item_id, content_index)
            .await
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
        if let crate::ReadRequest::Timeline {
            session_id,
            turn_id,
            ..
        } = &request
        {
            if let Some(active) = self
                .active
                .get_mut(session_id)
                .filter(|active| active.turn.id == *turn_id)
            {
                active.temporary_parts.timeline_changed(*turn_id);
            }
        }
        let mut item_lease = None;
        let result = match request {
            crate::ReadRequest::DebugTurns {
                session_id,
                branch_id,
                before,
            } => match self.store.session(session_id).await {
                Ok(target) if target.root_id == root => self
                    .store
                    .debug_turns(session_id, branch_id, before)
                    .await
                    .map(|page| crate::ReadPage::DebugTurns { page }),
                Ok(_) => Err(AppError::Forbidden.into()),
                Err(error) => Err(error),
            },
            crate::ReadRequest::DebugItems {
                session_id,
                branch_id,
                turn_id,
                position,
            } => match self.store.session(session_id).await {
                Ok(target) if target.root_id == root => self
                    .store
                    .debug_items(session_id, branch_id, turn_id, position)
                    .await
                    .map(|page| crate::ReadPage::DebugItems { page }),
                Ok(_) => Err(AppError::Forbidden.into()),
                Err(error) => Err(error),
            },
            crate::ReadRequest::DebugItemDetail {
                session_id,
                branch_id,
                item_id,
            } => match self.store.session(session_id).await {
                Ok(target) if target.root_id == root => self
                    .store
                    .debug_item_detail(session_id, branch_id, item_id)
                    .await
                    .map(|detail| crate::ReadPage::DebugItemDetail { detail }),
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
                .map(|mut page| {
                    if let Some(active) = self.active.get(&session) {
                        Self::overlay_history(&mut page, active);
                    }
                    crate::ReadPage::History { page }
                }),
            crate::ReadRequest::Items {
                session_id,
                turn_id,
                position,
            } => match self.store.session(session_id).await {
                Ok(target) if target.root_id == root => {
                    let temporary = self
                        .active
                        .get(&session_id)
                        .filter(|active| active.turn.id == turn_id)
                        .map(|active| {
                            active
                                .temporary_parts
                                .parts
                                .iter()
                                .filter_map(|part| active.temporary_parts.view(part, turn_id))
                                .collect()
                        })
                        .unwrap_or_default();
                    self.store
                        .item_page(session_id, turn_id, position, temporary)
                        .await
                        .map(|page| {
                            item_lease = Some(ReadRange::Items(page.range.clone()));
                            crate::ReadPage::Items { page }
                        })
                }
                Ok(_) => Err(AppError::Forbidden.into()),
                Err(error) => Err(error),
            },
            crate::ReadRequest::Timeline {
                session_id,
                turn_id,
                position,
            } => match self.store.session(session_id).await {
                Ok(target) if target.root_id == root => {
                    let live_facts = self
                        .active
                        .get(&session_id)
                        .filter(|a| a.turn.id == turn_id)
                        .map(|a| a.temporary_parts.timeline_facts(turn_id))
                        .unwrap_or_default();
                    let temporary = Self::temporary_identities(&live_facts);
                    self.store
                        .timeline_page(session_id, turn_id, position, temporary, live_facts)
                        .await
                        .and_then(|page| {
                            Self::materialize_timeline(self.active.get(&session_id), turn_id, page)
                        })
                }
                Ok(_) => Err(AppError::Forbidden.into()),
                Err(error) => Err(error),
            },
            crate::ReadRequest::GroupItems {
                session_id,
                turn_id,
                group,
                position,
            } => match self.store.session(session_id).await {
                Ok(target) if target.root_id == root => {
                    let live_facts = self
                        .active
                        .get(&session_id)
                        .filter(|a| a.turn.id == turn_id)
                        .map(|a| a.temporary_parts.timeline_facts(turn_id))
                        .unwrap_or_default();
                    let temporary = Self::temporary_identities(&live_facts);
                    self.store
                        .group_items_page(
                            session_id, turn_id, group, position, temporary, live_facts,
                        )
                        .await
                        .and_then(|page| {
                            let items = Self::materialize_temporary(
                                self.active.get(&session_id),
                                turn_id,
                                page.items,
                            )?;
                            let page = crate::ItemPage {
                                range: page.range,
                                items,
                            };
                            item_lease = Some(ReadRange::GroupItems(page.range.clone()));
                            Ok(crate::ReadPage::Items { page })
                        })
                }
                Ok(_) => Err(AppError::Forbidden.into()),
                Err(error) => Err(error),
            },
            crate::ReadRequest::ItemDetail {
                session_id,
                item_id,
            } => match self.store.session(session_id).await {
                Ok(target) if target.root_id == root => self
                    .item_detail(session_id, item_id)
                    .await
                    .map(|detail| crate::ReadPage::ItemDetail {
                        range_id: uuid::Uuid::new_v4().to_string(),
                        detail,
                    }),
                Ok(_) => Err(AppError::Forbidden.into()),
                Err(error) => Err(error),
            },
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
        let range = match &page {
            crate::ReadPage::History { page } => Some((
                page.range.range_id.clone(),
                ReadRange::Turns(page.range.turn_ids.iter().copied().collect()),
            )),
            crate::ReadPage::Timeline { page } => Some((
                page.range.range_id.clone(),
                ReadRange::Timeline {
                    turn_id: page.range.turn_id,
                    direct: page
                        .rows
                        .iter()
                        .filter_map(|row| match row {
                            crate::TimelineRow::Item { item } => Some(item.id),
                            _ => None,
                        })
                        .collect(),
                },
            )),
            crate::ReadPage::Items { page } => {
                item_lease.map(|lease| (page.range.range_id.clone(), lease))
            }
            crate::ReadPage::ItemDetail { range_id, detail } => Some((
                range_id.clone(),
                ReadRange::Detail {
                    turn_id: detail.turn_id,
                    item_id: detail.id,
                },
            )),
            crate::ReadPage::Queue { range_id, page } => Some((
                range_id.clone(),
                ReadRange::Turns(page.turns.iter().map(|turn| turn.id).collect()),
            )),
            // Debug reads are durable snapshots, not live leases; a branch prefix
            // must not acquire updates from the active tail beyond that prefix.
            crate::ReadPage::DebugTurns { .. }
            | crate::ReadPage::DebugItems { .. }
            | crate::ReadPage::DebugItemDetail { .. }
            | crate::ReadPage::Communications { .. }
            | crate::ReadPage::Error { .. } => None,
        };
        let active_ids = range
            .as_ref()
            .map(|(_, range)| {
                self.active
                    .values()
                    .map(|active| active.turn.id)
                    .filter(|id| range.contains(id))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let watcher = self.watchers.get_mut(&observer).ok_or(AppError::NotFound)?;
        watcher.send(Observed::Page {
            registration,
            request_id,
            page,
            budget: None,
        })?;
        watcher.active.extend(active_ids);
        if let Some((range_id, range)) = range {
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
            turns: Vec::new(),
            items: Vec::new(),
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
                snapshot.branches = self
                    .store
                    .branches(session_id)
                    .await?
                    .iter()
                    .map(Into::into)
                    .collect();
                let mut page = self
                    .store
                    .history_page(
                        session_id,
                        session.selected_branch_id,
                        crate::HistoryPosition::Latest,
                        history_limit,
                    )
                    .await?;
                if let Some(active) = self.active.get(&session_id) {
                    Self::overlay_history(&mut page, active);
                }
                snapshot.history = Some(page.range);
                snapshot.turns = page.turns;
                snapshot.items = page.items;
                let queue = self
                    .store
                    .queue_page(session_id, session.selected_branch_id, None)
                    .await?;
                snapshot.queue_next = queue.next;
                snapshot.queue_range_id = Some(uuid::Uuid::new_v4().to_string());
                snapshot.turns.extend(queue.turns);
                snapshot.items.extend(queue.items);
                snapshot.communications =
                    self.store.communication_page(session.root_id, None).await?;
            }
        }
        Ok(snapshot)
    }
    async fn withdraw(&mut self, session_id: SessionId, item_id: ItemId) -> Result<()> {
        if self
            .active
            .values()
            .any(|active| active.reservations.contains_key(&item_id))
            || self.branch_pending.contains_key(&session_id)
        {
            return Err(AppError::Busy.into());
        }
        self.store.withdraw(session_id, item_id).await?;
        if let Some(active) = self.active.get_mut(&session_id) {
            active.promoted.remove(&item_id);
        }
        let session = self.store.session(session_id).await?;
        self.publish(Change::QueueChanged { session_id }, Some(&session));
        self.publish_session(session_id).await?;
        self.scheduler.wake();
        Ok(())
    }
    async fn cancel(&mut self, session_id: SessionId, item_id: ItemId) -> Result<()> {
        let item = self.store.item(item_id).await?;
        if item.session_id != session_id {
            return Err(AppError::NotFound.into());
        }
        if !matches!(
            &item.body,
            ash_core::ItemBody::Message {
                source: ash_core::MessageSource::User,
                submission: Some(_),
                ..
            }
        ) {
            return Err(AppError::Conflict.into());
        }
        if let Some(active) = self
            .active
            .get(&session_id)
            .filter(|a| a.turn.id == item.turn_id)
        {
            self.goal_drivers
                .disarm(active.session.root_id, crate::GoalDisarmReason::Stop);
            active.cancellation.cancel();
        }
        Ok(())
    }
    async fn cancel_turn(&mut self, session_id: SessionId, turn_id: TurnId) -> Result<()> {
        let turn = self.store.turn(turn_id).await?;
        if turn.session_id != session_id {
            return Err(AppError::NotFound.into());
        }
        match turn.state {
            ash_core::TurnState::Finished { .. } => Ok(()),
            ash_core::TurnState::Running { .. } => {
                let active = self
                    .active
                    .get(&session_id)
                    .filter(|active| active.turn.id == turn_id)
                    .ok_or(AppError::Conflict)?;
                self.goal_drivers
                    .disarm(active.session.root_id, crate::GoalDisarmReason::Stop);
                active.cancellation.cancel();
                Ok(())
            }
            ash_core::TurnState::Pending { .. } | ash_core::TurnState::Withdrawn { .. } => {
                Err(AppError::Conflict.into())
            }
        }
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
                let result = if let BranchAction::Edit { item_id, .. } = action {
                    match self.store.item(item_id).await {
                        Ok(item) => {
                            let draft = match &item.body {
                                ash_core::ItemBody::Message { content, .. } => {
                                    Ok(crate::turn_parts::content(content))
                                }
                                _ => Err(AppError::Conflict.into()),
                            };
                            match draft {
                                Ok(draft) => self
                                    .snapshot(Scope::Session { session_id })
                                    .await
                                    .map(|snapshot| BranchChange {
                                        snapshot,
                                        draft: Some(draft),
                                    }),
                                Err(error) => Err(error),
                            }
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
                let root = self.store.session(session_id).await;
                match root {
                    Ok(session) => self
                        .goal_drivers
                        .disarm(session.root_id, crate::GoalDisarmReason::Branch),
                    Err(error) => {
                        let _ = reply.send(Err(error));
                        return;
                    }
                }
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
                        turn_id,
                        input_item_id,
                    } => {
                        let (_, _, fresh) = self
                            .store
                            .regenerate(turn_id, branch_id, input_item_id, revision)
                            .await?;
                        if fresh {
                            self.scheduler.enable(session_id);
                        }
                        None
                    }
                    BranchAction::Edit { branch_id, item_id } => {
                        let (_, draft) = self.store.edit(item_id, branch_id, revision).await?;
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
                for watcher in self.watchers.values_mut() {
                    let registrations: Vec<_> = watcher
                        .scopes
                        .iter()
                        .filter(|(_, (scope, _, _))| *scope == snapshot.scope)
                        .map(|(registration, (_, _, limit))| (*registration, *limit))
                        .collect();
                    for (registration, limit) in registrations {
                        let replacement = &snapshots[&limit];
                        let mut ranges = BTreeMap::new();
                        if let Some(range) = &replacement.history {
                            ranges.insert(
                                range.range_id.clone(),
                                ReadRange::Turns(range.turn_ids.iter().copied().collect()),
                            );
                        }
                        if let Some(range_id) = &replacement.queue_range_id {
                            ranges.insert(
                                range_id.clone(),
                                ReadRange::Turns(
                                    replacement
                                        .turns
                                        .iter()
                                        .filter(|turn| {
                                            matches!(
                                                turn.state,
                                                ash_core::TurnState::Pending { .. }
                                            )
                                        })
                                        .map(|turn| turn.id)
                                        .collect(),
                                ),
                            );
                        }
                        watcher.ranges.insert(registration, ranges);
                        watcher.active.extend(
                            replacement
                                .turns
                                .iter()
                                .filter(|turn| turn.is_running())
                                .map(|turn| turn.id),
                        );
                        let _ = watcher.send(Observed::Snapshot {
                            registration,
                            snapshot: replacement.clone(),
                            budget: None,
                        });
                    }
                }
                Ok(BranchChange { snapshot, draft })
            }
            .await;
            let _ = pending.reply.send(result);
        }
        Ok(())
    }

    /// Policy proposes an intent; only Runtime grants a Scheduler permission.
    /// Called for fresh accepted inputs, never for observations or request replays.
    pub(crate) async fn request_progression(
        &mut self,
        session: &Session,
        cause: InputCause,
    ) -> Result<()> {
        if matches!(cause, InputCause::User(_)) {
            self.goal_drivers
                .disarm(session.root_id, crate::GoalDisarmReason::Input);
        }
        match progression::input_intent(cause) {
            Intent::QueueOnly => {}
            Intent::StartQueued => self.scheduler.enable(session.id),
            Intent::WakeEnabledBot => {
                let eligibility = Eligibility {
                    bot_enabled: self.store.bot_enabled(session.id).await?,
                    paused: self.scheduler.is_paused(&session.id),
                    stopping: self.is_stopping(session),
                };
                if eligibility.automatically_wakeable() {
                    self.scheduler.enable(session.id);
                }
            }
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
                if let Err(error) = self.apply_bot_threads_enabled(root_id, false).await {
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
        self.goal_drivers.disarm(id, crate::GoalDisarmReason::Stop);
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
        if let Some(owner) = self.store.bot_thread_owner(root_id).await? {
            if self.store.bot_enabled(owner).await? != Some(true) {
                return Err(AppError::Forbidden.into());
            }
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
            if self.store.bot_thread_owner(session_id).await?.is_some() {
                return Err(AppError::Forbidden.into());
            }
            let role = if self.store.bot_enabled(session_id).await?.is_some() {
                ExecutionRole::Bot
            } else {
                ExecutionRole::Ordinary
            };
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
            let workspace = self.store.workspace(session_id).await?;
            if !self
                .store
                .bot_workspace_allowed(session.root_id, workspace.id)
                .await?
            {
                return Err(AppError::Forbidden.into());
            }
            let session = self.resolve_model(session, role.is_bot()).await?;
            let mut branch = self.store.branch(session.selected_branch_id).await?;
            let turn = self.store.compact(session.selected_branch_id).await?;
            branch.head = Some(ash_core::TurnHead::Running { turn_id: turn.id });
            Ok((
                session,
                turn,
                branch,
                ExecutionEnvironment { workspace, role },
            ))
        }
        .await;
        match result {
            Ok((session, turn, branch, environment)) => {
                self.start(&session, &turn, Vec::new(), environment, Some(reply));
                self.publish_started_turn(&session, &turn);
                self.publish(
                    Change::Branch {
                        branch: (&branch).into(),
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
            if !self.store.bot_threads(id).await?.is_empty() {
                return Err(AshError::Config(
                    "请先删除已接入的外部会话，再删除 Bot".into(),
                ));
            }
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
        let root = session.root_id;
        self.store.update_session(session, expected).await?;
        if value {
            self.goal_drivers
                .disarm(root, crate::GoalDisarmReason::Inactive);
        }
        self.publish_session(session_id).await
    }
    async fn save_extensions(&mut self, config: crate::ExtensionConfiguration) -> Result<()> {
        let path = self.resources.config.data_dir.join("extensions.json");
        let (skills, mcp) =
            tokio::task::spawn_blocking(move || crate::settings::write_extensions(&path, config))
                .await
                .map_err(|error| AshError::Config(error.into()))??;
        if skills {
            self.resources.refresh_skills();
        }
        if mcp {
            self.resources.refresh_mcp();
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
        // YAML is already replaced; keep the live pair unchanged if this write fails.
        self.store
            .set_preference("model".into(), selected.clone())
            .await?;
        self.models = Arc::new(models);
        self.selected = selected;
        Ok(())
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
                            let mut internal_owner = false;
                            for session in deleted {
                                self.goal_drivers.forget(session.id);
                                internal_owner |=
                                    self.store.internal_workspace(session.project_id).await?;
                                self.publish(
                                    Change::SessionDeleted {
                                        session_id: session.id,
                                    },
                                    Some(&session),
                                );
                            }
                            if internal_owner {
                                self.refresh_project_navigation().await?;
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
            let busy = self.goal_drivers.armed(root)
                || self.active.values().any(|v| v.session.root_id == root)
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
        self.goal_drivers.clear();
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
#[path = "runtime_goal_tests.rs"]
mod goal_tests;

#[cfg(test)]
#[path = "runtime_publication_tests.rs"]
mod publication_tests;

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod step_tests;
