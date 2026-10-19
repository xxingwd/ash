use crate::{
    context,
    observation::{Observed, Watcher},
    project::{self, Environment},
    storage::{self, Result, Store},
    AppConfig, Change, EntryView, ForkPoint, ModelList, Models, Observer, Preview, Project, Scope,
    Session, SessionView, Snapshot,
};
use ash_agent::{
    engine::{self, Committer, EngineEvent, Events},
    Agent, AgentConfig, Profile, BASE_INSTRUCTIONS,
};
use ash_core::{
    AppError, AshError, CancellationToken, Entry, EntryBody, EntryId, Input, InputSource,
    ProjectId, SessionId, ToolCallId, ToolContext, ToolOutput, Turn, TurnId, TurnKind, TurnResult,
    TurnStats,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot, Mutex, OnceCell, OwnedSemaphorePermit, Semaphore},
    task::JoinSet,
    time::Instant,
};

pub(crate) type Reply<T> = oneshot::Sender<Result<T>>;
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
    Entry {
        id: EntryId,
        reply: Reply<Arc<Entry>>,
    },
    Send {
        session_id: SessionId,
        entry_id: EntryId,
        input: Input,
        in_reply_to: Option<EntryId>,
        source: Option<ToolContext>,
        reply: Reply<()>,
    },
    ReadSession {
        id: SessionId,
        reply: Reply<Snapshot>,
    },
    CopySession {
        source: SessionId,
        destination: SessionId,
        point: Option<ForkPoint>,
        reply: Reply<()>,
    },
    Withdraw {
        session_id: SessionId,
        entry_id: EntryId,
        reply: Reply<()>,
    },
    Cancel {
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
            Self::Entry { reply, .. } => {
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

type EnvironmentCells = BTreeMap<(ProjectId, String), Arc<OnceCell<Arc<Environment>>>>;
pub(crate) struct Resources {
    pub config: Arc<AppConfig>,
    pub sender: mpsc::WeakSender<Queued>,
    pub bytes: Arc<Semaphore>,
    environments: Mutex<EnvironmentCells>,
}
impl Resources {
    pub fn new(
        config: Arc<AppConfig>,
        sender: mpsc::WeakSender<Queued>,
        bytes: Arc<Semaphore>,
    ) -> Self {
        Self {
            config,
            sender,
            bytes,
            environments: Mutex::new(BTreeMap::new()),
        }
    }
    async fn agent(&self, session: Session, project: Project, models: &Models) -> Result<Agent> {
        let data = self.config.data_dir.clone();
        let extensions = tokio::task::spawn_blocking(move || project::read_extensions(&data))
            .await
            .map_err(|e| AshError::Config(e.to_string()))??;
        let key = (project.id, storage::encode(&extensions)?);
        let cell = {
            let mut cache = self.environments.lock().await;
            if cache.len() >= 16 {
                if let Some(key) = cache
                    .iter()
                    .find(|(_, cell)| cell.get().is_some_and(|env| Arc::strong_count(env) == 1))
                    .map(|(key, _)| key.clone())
                {
                    cache.remove(&key);
                }
            }
            if cache.len() >= 16 && !cache.contains_key(&key) {
                Arc::new(OnceCell::new())
            } else {
                cache.entry(key).or_default().clone()
            }
        };
        let environment = cell
            .get_or_try_init(|| async {
                project::environment(project.directory, self.config.clone(), extensions)
                    .await
                    .map(Arc::new)
            })
            .await?
            .clone();
        let tools = crate::collaboration::tools(self.sender.clone(), self.bytes.clone(), &session);
        models
            .prepare(session.config.model.as_str())
            .map_err(|e| AshError::Config(e.to_string()))?;
        let limit = models
            .context_window(session.config.model.as_str())
            .map_err(|e| AshError::Config(e.to_string()))?;
        tokio::task::spawn_blocking(move || project::configure(&environment, &session, limit))
            .await
            .map_err(|e| AshError::Config(e.to_string()))?
            .map(|agent| agent.pushing_tools(tools))
    }
}
pub(crate) struct Active {
    pub turn: Turn,
    pub session: Session,
    pub cancellation: CancellationToken,
    pub task_id: tokio::task::Id,
    pub compact_reply: Option<Reply<()>>,
}
pub(crate) struct Reservation {
    pub turn_id: TurnId,
    pub entry_id: EntryId,
    pub call_id: ToolCallId,
    pub input: Arc<Entry>,
}
pub(crate) struct AgentWait {
    pub context: ToolContext,
    pub targets: Vec<SessionId>,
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
pub(crate) struct Runtime {
    pub store: Store,
    pub resources: Arc<Resources>,
    pub selected: String,
    models: Arc<Models>,
    pub active: HashMap<SessionId, Active>,
    pub enabled: BTreeSet<SessionId>,
    order: VecDeque<SessionId>,
    pub stopping: HashMap<SessionId, Vec<Reply<()>>>,
    pub reservations: HashMap<EntryId, Reservation>,
    pub waits: Vec<AgentWait>,
    drains: Vec<(SessionId, Reply<()>)>,
    deletions: HashMap<SessionId, DeleteReply>,
    watchers: HashMap<u64, Watcher>,
    next_observer: u64,
    tasks: JoinSet<engine::Outcome>,
    events: mpsc::Sender<EngineEvent>,
    event_receiver: mpsc::Receiver<EngineEvent>,
    previews: HashMap<EntryId, Preview>,
    dirty_previews: HashSet<EntryId>,
    next_preview: Option<Instant>,
    limits: engine::Limits,
    shutting_down: bool,
    shutdown_reply: Option<Reply<()>>,
    schedule: bool,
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
            enabled: BTreeSet::new(),
            order: VecDeque::new(),
            stopping: HashMap::new(),
            reservations: HashMap::new(),
            waits: Vec::new(),
            drains: Vec::new(),
            deletions: HashMap::new(),
            watchers: HashMap::new(),
            next_observer: 0,
            tasks: JoinSet::new(),
            events,
            event_receiver,
            previews: HashMap::new(),
            dirty_previews: HashSet::new(),
            next_preview: None,
            limits: engine::Limits {
                models: Arc::new(Semaphore::new(8)),
                tools: Arc::new(Semaphore::new(16)),
            },
            shutting_down: false,
            shutdown_reply: None,
            schedule: false,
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
        self.resources.environments.lock().await.clear();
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
            if self.schedule && !self.shutting_down {
                self.schedule = false;
                self.dispatch().await?;
            }
            if self.settle_pending {
                self.settle_pending = false;
                self.settle().await?;
            }
            if self.shutting_down && self.tasks.is_empty() {
                return Ok(());
            }
            let deadline = self.next_preview;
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
                } => self.flush_previews(),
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
            Command::Entry { id, reply } => {
                let _ = reply.send(self.store.entry(id).await);
            }
            Command::ReadSession { id, reply } => {
                let _ = reply.send(self.snapshot(Scope::Session { session_id: id }).await);
            }
            Command::CopySession {
                source,
                destination,
                point,
                reply,
            } => {
                let result = self.store.copy_session(source, destination, point).await;
                let result = if result.is_ok() {
                    self.publish_session(destination).await
                } else {
                    result
                };
                let _ = reply.send(result);
            }
            Command::Send {
                session_id,
                entry_id,
                input,
                in_reply_to,
                source,
                reply,
            } => {
                let result = self
                    .send_input(session_id, entry_id, input, in_reply_to, source)
                    .await;
                let _ = reply.send(result);
            }
            Command::Withdraw {
                session_id,
                entry_id,
                reply,
            } => {
                let result = self.withdraw(session_id, entry_id).await;
                let _ = reply.send(result);
            }
            Command::Cancel {
                session_id,
                turn_id,
                reply,
            } => {
                let result = self.cancel(session_id, turn_id).await;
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
            Command::RefreshSkills { reply } => {
                self.resources.environments.lock().await.clear();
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
        let active_turn = self.active.get(&id).map(|v| v.turn.clone());
        let stopping = self.is_stopping(&session);
        Ok(SessionView {
            session,
            active_turn,
            last_turn: self.store.last_turn(id).await?,
            queued: self.store.queued_count(id).await?,
            dispatch_enabled: self.enabled.contains(&id),
            stopping,
            usage: self.store.usage(id).await?,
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
            || self.stopping.contains_key(&session.id)
            || self.stopping.contains_key(&session.root_id)
    }
    pub fn enable(&mut self, id: SessionId) {
        if self.enabled.insert(id) {
            self.order.push_back(id);
        }
        self.schedule = true;
    }
    pub(crate) fn disable(&mut self, id: SessionId) {
        self.enabled.remove(&id);
        self.order.retain(|v| *v != id);
    }
    pub async fn create_session(
        &mut self,
        id: SessionId,
        project_id: ProjectId,
        parent: Option<SessionId>,
        profile: Option<String>,
        model: Option<String>,
    ) -> Result<()> {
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
        let session = Session {
            id,
            project_id,
            parent_id: parent,
            root_id: root,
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
            created_at: storage::now(),
        };
        self.store.create_session(session).await?;
        self.publish_session(id).await
    }
    pub async fn send_input(
        &mut self,
        session_id: SessionId,
        entry_id: EntryId,
        input: Input,
        in_reply_to: Option<EntryId>,
        source: Option<ToolContext>,
    ) -> Result<()> {
        if input.is_empty() {
            return Err(AshError::Config("input must not be empty".into()));
        }
        if serde_json::to_vec(&input)
            .map_err(|e| AshError::Config(e.to_string()))?
            .len()
            > 8 * 1024 * 1024
        {
            return Err(AppError::PayloadTooLarge.into());
        }
        let session = self.store.session(session_id).await?;
        let source = if let Some(context) = source {
            self.validate_context(&context)?;
            self.authorize_message(&context, &session).await?;
            InputSource::Agent {
                turn_id: context.turn_id,
                entry_id: context.entry_id,
                tool_call_id: context.tool_call_id,
            }
        } else {
            InputSource::User
        };
        // Existing identities confirm the original commit even behind a new stop barrier.
        if let Some(existing) = match self.store.entry(entry_id).await {
            Ok(entry) => Some(entry),
            Err(AshError::App(AppError::NotFound)) => None,
            Err(error) => return Err(error),
        } {
            if existing.session_id == session_id
                && matches!(&existing.body,EntryBody::Input{ input:saved,source:origin,in_reply_to:reply,..} if saved==&input && origin==&source && reply==&in_reply_to)
            {
                return Ok(());
            }
            return Err(AppError::Conflict.into());
        }
        if self.is_stopping(&session) {
            return Err(AppError::Busy.into());
        }
        let (entry, fresh) = self
            .store
            .send(session_id, entry_id, input, source, in_reply_to)
            .await?;
        if fresh {
            self.enable(session_id);
            self.publish(
                Change::Entry {
                    view: EntryView::new(entry),
                },
                Some(&session),
            );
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
    async fn dispatch(&mut self) -> Result<()> {
        let count = self.order.len();
        for _ in 0..count {
            if self.active.len() >= 32 {
                break;
            }
            let Some(id) = self.order.pop_front() else {
                break;
            };
            if !self.enabled.contains(&id) {
                continue;
            }
            self.order.push_back(id);
            if self.active.contains_key(&id) {
                continue;
            }
            let session = self.store.session(id).await?;
            if self.is_stopping(&session) {
                self.disable(id);
                continue;
            }
            let Some(input) = self.store.pending_head(id).await? else {
                self.disable(id);
                self.publish_session(id).await?;
                self.settle_pending = true;
                continue;
            };
            if self.reservations.contains_key(&input.id) {
                continue;
            }
            let session = self.resolve_model(session).await?;
            let turn = self.store.claim(id, Some(input.id)).await?;
            // The claim transaction is already durable. This pause exists only so a
            // fault-injection subprocess can be killed before the turn task is spawned.
            Self::pause_after_claim().await;
            self.start(session, turn, None).await;
            let input = self.store.entry(input.id).await?;
            self.publish(
                Change::Entry {
                    view: EntryView::new(input),
                },
                Some(&self.store.session(id).await?),
            );
            self.publish_session(id).await?;
        }
        Ok(())
    }
    async fn start(&mut self, session: Session, turn: Turn, compact_reply: Option<Reply<()>>) {
        let resources = self.resources.clone();
        let models = self.models.clone();
        let store = self.store.clone();
        let events = self.events.clone();
        let limits = self.limits.clone();
        let cancellation = CancellationToken::new();
        let cancel = cancellation.clone();
        let session_copy = session.clone();
        let turn_copy = turn.clone();
        let handle = self.tasks.spawn(async move {
            let committer = Committer::new(turn_copy.id, events.clone());
            let setup = async {
                let project = store.project(session_copy.project_id).await?;
                let agent = resources.agent(session_copy, project, &models).await?;
                let context = context::load(
                    &store,
                    turn_copy.session_id,
                    if turn_copy.kind == TurnKind::Input {
                        Some(turn_copy.id)
                    } else {
                        None
                    },
                )
                .await?;
                Ok::<_, AshError>((agent, context))
            };
            let setup = tokio::select! {
                result = setup => result,
                _ = cancel.cancelled() => Err(AshError::Cancelled),
            };
            match setup {
                Ok((agent, context)) if !cancel.is_cancelled() => {
                    engine::run(
                        models,
                        agent,
                        context,
                        engine::Execution {
                            session_id: turn_copy.session_id,
                            kind: turn_copy.kind,
                            committer,
                            events: Events::new(turn_copy.id, events),
                            cancellation: cancel,
                            limits,
                        },
                    )
                    .await
                }
                Ok(_) => committer.finish(TurnResult::Cancelled, TurnStats::default()),
                Err(AshError::Cancelled) => {
                    committer.finish(TurnResult::Cancelled, TurnStats::default())
                }
                Err(error) => {
                    committer.finish(TurnResult::Failed(error.to_string()), TurnStats::default())
                }
            }
        });
        self.active.insert(
            session.id,
            Active {
                turn,
                session,
                cancellation,
                task_id: handle.id(),
                compact_reply,
            },
        );
    }
    async fn engine_event(&mut self, event: EngineEvent) -> Result<()> {
        match event {
            EngineEvent::Commit(request) => {
                self.settle_pending = true;
                let active = self.active.values().find(|v| v.turn.id == request.turn_id);
                let Some(active) = active else {
                    let _ = request.reply.send(Err(AppError::Conflict.into()));
                    return Ok(());
                };
                let session = active.session.clone();
                let consumed: Vec<_> = self
                    .reservations
                    .values()
                    .filter(|r| r.turn_id == request.turn_id && r.entry_id == request.entry_id)
                    .map(|r| (r.input.id, r.call_id.clone()))
                    .collect();
                let result = self
                    .store
                    .commit(
                        request.turn_id,
                        request.entry_id,
                        request.content,
                        request.usage,
                        consumed.clone(),
                    )
                    .await;
                match result {
                    Ok(entry) => {
                        self.reservations.retain(|_, r| {
                            r.entry_id != request.entry_id || r.turn_id != request.turn_id
                        });
                        self.previews.remove(&request.entry_id);
                        self.dirty_previews.remove(&request.entry_id);
                        self.publish(
                            Change::Entry {
                                view: EntryView::new(entry.clone()),
                            },
                            Some(&session),
                        );
                        for (id, _) in consumed {
                            let input = self.store.entry(id).await?;
                            self.publish(
                                Change::Entry {
                                    view: EntryView::new(input),
                                },
                                Some(&session),
                            );
                        }
                        if let Some(active) = self.active.get_mut(&session.id) {
                            active.turn.confirmed_usage = request.usage;
                        }
                        self.publish_session(session.id).await?;
                        let _ = request.reply.send(Ok(entry));
                        self.schedule = true;
                    }
                    Err(error) => {
                        let _ = request.reply.send(Err(error));
                    }
                }
            }
            EngineEvent::Preview { turn_id, preview } => self.preview(turn_id, preview),
        }
        Ok(())
    }
    async fn completed(
        &mut self,
        result: std::result::Result<(tokio::task::Id, engine::Outcome), tokio::task::JoinError>,
    ) -> Result<()> {
        self.settle_pending = true;
        let (task_id, outcome) = match result {
            Ok(value) => value,
            Err(error) => {
                let id = error.id();
                let active = self
                    .active
                    .values()
                    .find(|v| v.task_id == id)
                    .ok_or(AppError::Conflict)?;
                (
                    id,
                    engine::Outcome {
                        turn_id: active.turn.id,
                        result: TurnResult::Failed(format!("execution task failed: {error}")),
                        usage: active.turn.confirmed_usage,
                    },
                )
            }
        };
        let id = self
            .active
            .iter()
            .find(|(_, v)| v.task_id == task_id && v.turn.id == outcome.turn_id)
            .map(|(id, _)| *id)
            .ok_or(AppError::Conflict)?;
        let active = self.active.remove(&id).ok_or(AppError::Conflict)?;
        let turn = self
            .store
            .finish(outcome.turn_id, outcome.result, outcome.usage)
            .await?;
        if matches!(
            turn.result,
            Some(TurnResult::Failed(_) | TurnResult::Interrupted)
        ) {
            self.disable(id);
        }
        self.reservations.retain(|_, r| r.turn_id != turn.id);
        self.previews.retain(|_, p| p.turn_id != turn.id);
        self.dirty_previews
            .retain(|id| self.previews.contains_key(id));
        self.publish(Change::Turn { turn: turn.clone() }, Some(&active.session));
        self.publish_session(id).await?;
        if let Some(reply) = active.compact_reply {
            let result = match turn.result {
                Some(TurnResult::Failed(error)) => Err(AshError::Config(error)),
                Some(TurnResult::Cancelled) => Err(AshError::Cancelled),
                _ => Ok(()),
            };
            let _ = reply.send(result);
        }
        self.schedule = true;
        Ok(())
    }
    fn preview(&mut self, turn_id: TurnId, event: engine::Preview) {
        if matches!(event, engine::Preview::Context { .. }) {
            return;
        }
        let Some(active) = self.active.values().find(|v| v.turn.id == turn_id) else {
            return;
        };
        let session_id = active.session.id;
        let entry_id = event.entry_id();
        let preview = self.previews.entry(entry_id).or_insert_with(|| Preview {
            session_id,
            turn_id,
            entry_id,
            text: String::new(),
            thought: String::new(),
            truncated: false,
            tool: None,
        });
        match event {
            engine::Preview::Text { text, .. } => {
                append_tail(&mut preview.text, &text, &mut preview.truncated)
            }
            engine::Preview::Thought { text, .. } => {
                append_tail(&mut preview.thought, &text, &mut preview.truncated)
            }
            engine::Preview::Retrying { .. } => {
                preview.text.clear();
                preview.thought.clear();
                preview.tool = None;
            }
            engine::Preview::ToolStarted {
                id,
                name,
                arguments,
                ..
            } => {
                preview.tool = Some(serde_json::json!({ "id":id,"name":name,"arguments":arguments}))
            }
            engine::Preview::ToolFinished { id, result, .. } => {
                preview.tool = Some(serde_json::json!({ "id":id,"result":result}))
            }
            engine::Preview::Context { .. } => {}
        }
        if preview
            .tool
            .as_ref()
            .is_some_and(|v| v.to_string().len() > 8 * 1024)
        {
            preview.tool = Some(serde_json::json!({ "truncated":true}));
            preview.truncated = true;
        }
        self.dirty_previews.insert(entry_id);
        if self.next_preview.is_none() {
            self.next_preview = Some(Instant::now() + Duration::from_millis(50));
        }
    }
    fn flush_previews(&mut self) {
        self.next_preview = None;
        let ids = std::mem::take(&mut self.dirty_previews);
        for id in ids {
            if let Some(preview) = self.previews.get(&id).cloned() {
                let session = self
                    .active
                    .get(&preview.session_id)
                    .map(|v| v.session.clone());
                if let Some(session) = session {
                    self.publish(Change::Preview { preview }, Some(&session));
                }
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
        let (mut projects, mut sessions, mut entries, mut turns, mut previews) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        match &scope {
            Scope::Projects => projects = self.store.projects().await?,
            Scope::Project { project_id } => {
                projects.push(self.store.project(*project_id).await?);
                sessions = self.views(Some(*project_id), None).await?;
            }
            Scope::Session { session_id } => {
                let session = self.store.session(*session_id).await?;
                sessions = self.views(None, Some(session.root_id)).await?;
                entries = self
                    .store
                    .entries(*session_id)
                    .await?
                    .into_iter()
                    .map(EntryView::new)
                    .collect();
                let ids: HashSet<_> = entries.iter().map(|e| e.entry.id).collect();
                entries.extend(
                    self.store
                        .communications(session.root_id)
                        .await?
                        .into_iter()
                        .filter(|e| !ids.contains(&e.id))
                        .map(EntryView::new),
                );
                // Communication provenance resolves through immutable Turn ownership.
                for related in &sessions {
                    turns.extend(self.store.turns(related.session.id).await?);
                }
                let mut turn_ids: HashSet<_> = turns.iter().map(|t| t.id).collect();
                for entry in &entries {
                    if let EntryBody::Input {
                        source: InputSource::Agent { turn_id, .. },
                        ..
                    } = &entry.entry.body
                    {
                        if turn_ids.insert(*turn_id) {
                            match self.store.turn(*turn_id).await {
                                Ok(turn) => turns.push(turn),
                                Err(AshError::App(AppError::NotFound)) => {}
                                Err(error) => return Err(error),
                            }
                        }
                    }
                }
                previews = self
                    .previews
                    .values()
                    .filter(|v| v.session_id == *session_id)
                    .cloned()
                    .collect();
            }
        }
        Ok(Snapshot {
            scope,
            projects,
            sessions,
            entries,
            turns,
            previews,
        })
    }
    async fn withdraw(&mut self, session_id: SessionId, entry_id: EntryId) -> Result<()> {
        if self.reservations.contains_key(&entry_id) {
            return Err(AppError::Busy.into());
        }
        let entry = self.store.withdraw(session_id, entry_id).await?;
        let session = self.store.session(session_id).await?;
        self.publish(
            Change::Entry {
                view: EntryView::new(entry),
            },
            Some(&session),
        );
        self.publish_session(session_id).await?;
        self.schedule = true;
        Ok(())
    }
    async fn cancel(&mut self, session_id: SessionId, turn_id: TurnId) -> Result<()> {
        let turn = self.store.turn(turn_id).await?;
        if turn.session_id != session_id {
            return Err(AppError::NotFound.into());
        }
        if let Some(active) = self
            .active
            .get(&session_id)
            .filter(|v| v.turn.id == turn_id)
        {
            active.cancellation.cancel();
        }
        self.publish_session(session_id).await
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
            self.disable(target);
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
                self.enable(session.id);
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
            if self.active.len() >= 32
                || self.active.contains_key(&session_id)
                || self.is_stopping(&session)
                || self.store.queued_count(session_id).await? > 0
            {
                return Err(AppError::Busy.into());
            }
            let session = self.resolve_model(session).await?;
            let turn = self.store.claim(session_id, None).await?;
            Ok((session, turn))
        }
        .await;
        match result {
            Ok((session, turn)) => {
                // start only spawns the owner task; all fallible setup happens in that task.
                self.start(session, turn, Some(reply)).await;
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
        let barriers = self.stopping.keys().copied().collect::<Vec<_>>();
        for scope in barriers {
            let affected = self.store.sessions(None, Some(scope)).await?;
            let mut ids = affected.into_iter().map(|s| s.id).collect::<Vec<_>>();
            ids.push(scope);
            for id in &ids {
                self.disable(*id);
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
                    .any(|s| self.enabled.contains(&s.id));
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
        self.enabled.clear();
        self.order.clear();
        for active in self.active.values() {
            active.cancellation.cancel();
        }
        for wait in self.waits.drain(..) {
            let _ = wait.reply.send(Err(AshError::Cancelled));
        }
    }
}
fn append_tail(target: &mut String, text: &str, truncated: &mut bool) {
    target.push_str(text);
    if target.len() > 24 * 1024 {
        let mut at = target.len() - 24 * 1024;
        while !target.is_char_boundary(at) {
            at += 1;
        }
        target.drain(..at);
        *truncated = true;
    }
}
