use crate::{api::*, names, state::*, store};
use ash_agent::{AgentConfig, Runtime, Session};
use ash_core::{
    define_tool_with_timeout, with_tool_instructions, CancellationToken, ChildInfo, ChildView,
    CollaborationLifecycle, CollaborationView, SessionId, SessionIdentity, SessionInput,
    SessionView, Tool, ToolContext, ToolError, ToolTimeout,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, RwLock, Weak},
};
use tokio::sync::{MappedMutexGuard, Mutex, MutexGuard, Notify};

#[derive(Clone)]
pub struct AgentControl {
    inner: Arc<ControlInner>,
}

struct ControlInner {
    runtime: Runtime,
    definitions: BTreeMap<String, AgentConfig>,
    roots: RwLock<BTreeMap<SessionId, Arc<Root>>>,
}

impl Drop for ControlInner {
    fn drop(&mut self) {
        for root in self
            .roots
            .get_mut()
            .unwrap_or_else(|error| error.into_inner())
            .values()
        {
            root.stop.cancel();
        }
    }
}

struct Root {
    id: SessionId,
    state: Mutex<RootState>,
    updates: Notify,
    settled: Notify,
    stop: CancellationToken,
    directory: RwLock<Option<Arc<Directory>>>,
}

enum RootState {
    Unloaded,
    Loaded(Tree),
    Closed,
}

impl Root {
    fn new(id: SessionId) -> Self {
        Self {
            id,
            state: Mutex::new(RootState::Unloaded),
            updates: Notify::new(),
            settled: Notify::new(),
            stop: CancellationToken::new(),
            directory: RwLock::new(None),
        }
    }

    async fn lock(&self) -> Result<MappedMutexGuard<'_, Tree>, ToolError> {
        MutexGuard::try_map(self.state.lock().await, |state| match state {
            RootState::Loaded(tree) => Some(tree),
            RootState::Unloaded | RootState::Closed => None,
        })
        .map_err(|_| store::error("collaboration is not loaded or has closed"))
    }

    fn publish(&self, tree: &Tree) {
        let directory = Directory {
            lifecycle: tree.lifecycle,
            agents: tree
                .nodes
                .values()
                .map(|node| {
                    (
                        Arc::new(ChildInfo {
                            identity: node.identity,
                            name: node.name.clone(),
                            profile: node.profile.clone(),
                        }),
                        node.session.clone(),
                    )
                })
                .collect(),
        };
        *self
            .directory
            .write()
            .unwrap_or_else(|error| error.into_inner()) = Some(Arc::new(directory));
        self.updates.notify_waiters();
        self.settled.notify_waiters();
    }

    async fn delivery_failed(&self, error: ash_core::AshError) {
        if let Ok(mut tree) = self.lock().await {
            tree.delivery_error = Some(error.to_string());
            tree.lifecycle = Lifecycle::Unavailable;
            self.publish(&tree);
        }
    }
}

struct Directory {
    lifecycle: CollaborationLifecycle,
    agents: Vec<(Arc<ChildInfo>, Option<Session>)>,
}

const COLLAB_TOOLS: &[&str] = &["agent", "message", "list", "remove"];

impl AgentControl {
    pub fn new(runtime: Runtime, definitions: Vec<AgentConfig>) -> Result<Self, ToolError> {
        let mut catalog = BTreeMap::new();
        for definition in definitions {
            let name = definition
                .profile
                .as_ref()
                .ok_or_else(|| store::error("definition requires a profile"))?
                .name()
                .to_string();
            if catalog.insert(name.clone(), definition).is_some() {
                return Err(store::error(format!("duplicate profile: {name}")));
            }
        }
        if !catalog.contains_key("default") {
            return Err(store::error("default profile is required"));
        }
        Ok(Self {
            inner: Arc::new_cyclic(|inner: &Weak<ControlInner>| {
                let tools = inner.clone();
                let activation = inner.clone();
                let base = runtime.clone();
                let runtime = runtime
                    .with_initializer(move |config, identity| {
                        let agent = base
                            .initialize(config, identity)?
                            .restrict_tools(COLLAB_TOOLS);
                        if identity.is_root() {
                            let control = upgrade(&tools)?;
                            Ok(agent.installing_tools(control.tools()?)?)
                        } else {
                            Ok(agent)
                        }
                    })
                    .with_activation(move |identity| {
                        let weak = activation.clone();
                        Box::pin(async move {
                            if identity.is_root() {
                                upgrade(&weak)
                                    .map_err(|error| ash_core::AshError::Config(error.to_string()))?
                                    .restore(identity)
                                    .await
                                    .map_err(|error| {
                                        ash_core::AshError::Config(error.to_string())
                                    })?;
                            }
                            Ok(())
                        })
                    });
                ControlInner {
                    runtime,
                    definitions: catalog,
                    roots: RwLock::new(BTreeMap::new()),
                }
            }),
        })
    }

    #[must_use]
    pub fn runtime(&self) -> Runtime {
        self.inner.runtime.clone()
    }

    fn directory(&self) -> PathBuf {
        self.inner.runtime.session_directory()
    }

    pub(crate) fn tools(&self) -> Result<Vec<Arc<dyn Tool>>, ToolError> {
        let weak = Arc::downgrade(&self.inner);
        let agent = define_tool_with_timeout(
            "agent",
            "Create a direct child using a profile. Optional prompt queues its first task.",
            ToolTimeout::Disabled,
            move |ctx, args: AgentArgs| {
                let weak = weak.clone();
                async move { encode(upgrade(&weak)?.create(ctx, args).await?) }
            },
        )?;
        let profiles = self
            .inner
            .definitions
            .iter()
            .map(|(name, definition)| {
                format!(
                    "- {name}: {}",
                    definition
                        .profile
                        .as_ref()
                        .map(|profile| profile.description())
                        .unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let agent = with_tool_instructions(agent, format!(
            "Children execute their queued inputs in order. Their results arrive automatically as new inputs to this session. Only the root manages children.\n\nAvailable profiles (default: default):\n{profiles}"
        ));
        let weak = Arc::downgrade(&self.inner);
        let message = define_tool_with_timeout(
            "message",
            "Queue a message for a direct child by name.",
            ToolTimeout::Disabled,
            move |ctx, args: names::MessageArgs| {
                let weak = weak.clone();
                async move {
                    let control = upgrade(&weak)?;
                    let agent_id = control.named_agent(ctx.identity, &args.agent).await?;
                    encode(
                        control
                            .message(
                                ctx,
                                MessageArgs {
                                    agent_id,
                                    message: args.message,
                                },
                            )
                            .await?,
                    )
                }
            },
        )?;
        let weak = Arc::downgrade(&self.inner);
        let list = define_tool_with_timeout(
            "list",
            "List direct children and their session state, or inspect one by name.",
            ToolTimeout::Disabled,
            move |ctx, args: names::ListArgs| {
                let weak = weak.clone();
                async move {
                    let control = upgrade(&weak)?;
                    let agent_id = match args.agent {
                        Some(name) => Some(control.named_agent(ctx.identity, &name).await?),
                        None => None,
                    };
                    encode(control.list(ctx, ListArgs { agent_id }).await?)
                }
            },
        )?;
        let weak = Arc::downgrade(&self.inner);
        let remove = define_tool_with_timeout(
            "remove",
            "Delete an idle direct child with no queued inputs or undelivered results.",
            ToolTimeout::Disabled,
            move |ctx, args: names::RemoveArgs| {
                let weak = weak.clone();
                async move {
                    let control = upgrade(&weak)?;
                    let agent_id = control.named_agent(ctx.identity, &args.agent).await?;
                    encode(control.remove(ctx, RemoveArgs { agent_id }).await?)
                }
            },
        )?;
        Ok(vec![
            agent,
            with_tool_instructions(message, include_str!("../prompt.md")),
            list,
            remove,
        ])
    }

    fn root(&self, id: SessionId) -> Arc<Root> {
        self.inner
            .roots
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .entry(id)
            .or_insert_with(|| Arc::new(Root::new(id)))
            .clone()
    }

    fn loaded_root(&self, id: SessionId) -> Option<Arc<Root>> {
        self.inner
            .roots
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(&id)
            .cloned()
    }

    async fn ensure_tree(&self, identity: SessionIdentity) -> Result<Arc<Root>, ToolError> {
        let control = self.clone();
        run_command(async move {
            if !identity.is_root() {
                return Err(store::error("only the root manages children"));
            }
            let root = control.root(identity.id());
            let mut state = root.state.lock().await;
            match &*state {
                RootState::Closed => return Err(store::error("collaboration has closed")),
                RootState::Loaded(_) => {
                    drop(state);
                    return Ok(root);
                }
                RootState::Unloaded => {}
            }
            let mut tree = store::load(&control.directory(), root.id)
                .await?
                .unwrap_or_default();
            validate_tree(&tree, identity)?;
            let identities = tree
                .nodes
                .values()
                .map(|node| node.identity)
                .collect::<Vec<_>>();
            let sessions = control
                .inner
                .runtime
                .restore_children(&identities)
                .await
                .map_err(store::error)?;
            for (node, session) in tree.nodes.values_mut().zip(sessions) {
                node.session = Some(session);
            }
            root.publish(&tree);
            for node in tree.nodes.values() {
                if let Some(session) = &node.session {
                    control.route(&root, session.clone(), node.name.clone());
                }
            }
            *state = RootState::Loaded(tree);
            drop(state);
            Ok(root)
        })
        .await
    }

    pub async fn restore(&self, identity: SessionIdentity) -> Result<(), ToolError> {
        let mut root = self.ensure_tree(identity).await?;
        let requires_reload = {
            let tree = root.lock().await?;
            if tree.lifecycle == Lifecycle::Closing {
                return Err(store::error("collaboration is closing"));
            }
            tree.delivery_error.is_some()
                || tree
                    .nodes
                    .values()
                    .any(|node| node.session.as_ref().is_none_or(Session::is_closed))
        };
        if requires_reload {
            self.close(root.id).await?;
            root = self.ensure_tree(identity).await?;
        }
        let mut tree = root.lock().await?;
        if tree.lifecycle == Lifecycle::Unavailable {
            store::publish(&self.directory(), root.id, &tree).await?;
            tree.lifecycle = Lifecycle::Open;
            root.publish(&tree);
        }
        root.updates.notify_waiters();
        Ok(())
    }

    async fn named_agent(
        &self,
        identity: SessionIdentity,
        name: &str,
    ) -> Result<SessionId, ToolError> {
        self.ensure_tree(identity)
            .await?
            .lock()
            .await?
            .agent_id(name)
    }

    pub async fn create(
        &self,
        context: ToolContext,
        args: AgentArgs,
    ) -> Result<CreatedAgent, ToolError> {
        let control = self.clone();
        run_command(async move {
            if let Some(prompt) = &args.prompt {
                nonempty(prompt)?;
            }
            let config = control
                .inner
                .definitions
                .get(&args.profile)
                .ok_or_else(|| store::error(format!("unknown profile: {}", args.profile)))?
                .clone();
            let root = control.ensure_tree(context.identity).await?;
            let mut tree = root.lock().await?;
            require_open(&tree, &context)?;
            let identity = context.identity.child();
            let title = ash_core::Input::user(args.prompt.as_deref().unwrap_or("New agent"));
            let session = control
                .inner
                .runtime
                .create_child(&config, identity, &title)
                .await
                .map_err(store::error)?;
            let name = names::next_agent_name(&tree);
            let mut candidate = tree.clone();
            candidate.nodes.insert(
                identity.id(),
                Node {
                    identity,
                    name,
                    profile: args.profile,
                    session: Some(session.clone()),
                },
            );
            if let Err(failure) = store::publish(&control.directory(), root.id, &candidate).await {
                match failure {
                    store::SaveError::Unpublished(error) => {
                        let closed = session.close().await;
                        let deleted = control.inner.runtime.delete_child_session(identity).await;
                        if closed.is_err() || deleted.is_err() {
                            tree.lifecycle = Lifecycle::Unavailable;
                            root.publish(&tree);
                            return Err(store::error(format!(
                                "{error}; cleanup failed: close={closed:?}, delete={deleted:?}"
                            )));
                        }
                        return Err(error);
                    }
                    store::SaveError::Published(error) => {
                        *tree = candidate;
                        tree.lifecycle = Lifecycle::Unavailable;
                        root.publish(&tree);
                        control.route(
                            &root,
                            session.clone(),
                            tree.nodes[&identity.id()].name.clone(),
                        );
                        return Ok(CreatedAgent {
                            info: info(&tree.nodes[&identity.id()]),
                            created: true,
                            start_error: Some(error.to_string()),
                        });
                    }
                }
            }
            *tree = candidate;
            root.publish(&tree);
            control.route(
                &root,
                session.clone(),
                tree.nodes[&identity.id()].name.clone(),
            );
            let start_error = match args.prompt {
                Some(prompt) => session
                    .submit(SessionInput::Agent {
                        sender: context.identity,
                        input: prompt.into(),
                    })
                    .await
                    .err()
                    .map(|error| error.to_string()),
                None => None,
            };
            Ok(CreatedAgent {
                info: info(&tree.nodes[&identity.id()]),
                created: true,
                start_error,
            })
        })
        .await
    }

    pub async fn message(
        &self,
        context: ToolContext,
        args: MessageArgs,
    ) -> Result<MessageAccepted, ToolError> {
        let control = self.clone();
        run_command(async move {
            nonempty(&args.message)?;
            let root = control.ensure_tree(context.identity).await?;
            let tree = root.lock().await?;
            require_open(&tree, &context)?;
            let node = tree
                .nodes
                .get(&args.agent_id)
                .ok_or_else(|| store::error("unknown direct child"))?;
            let session = node
                .session
                .as_ref()
                .ok_or_else(|| store::error("child session is unavailable"))?;
            let submission = session
                .submit(SessionInput::Agent {
                    sender: context.identity,
                    input: args.message.into(),
                })
                .await
                .map_err(store::error)?;
            Ok(MessageAccepted {
                agent: node.name.clone(),
                input_id: submission.id(),
            })
        })
        .await
    }

    pub async fn list(&self, context: ToolContext, args: ListArgs) -> Result<Listing, ToolError> {
        let root = self.ensure_tree(context.identity).await?;
        let tree = root.lock().await?;
        match args.agent_id {
            Some(id) => Ok(Listing::Agent(info(
                tree.nodes
                    .get(&id)
                    .ok_or_else(|| store::error("unknown direct child"))?,
            ))),
            None => Ok(Listing::Children {
                agent: "root".into(),
                parent: None,
                agents: tree.nodes.values().map(info).collect(),
            }),
        }
    }

    pub async fn remove(
        &self,
        context: ToolContext,
        args: RemoveArgs,
    ) -> Result<RemovedAgent, ToolError> {
        let control = self.clone();
        run_command(async move {
            let root = control.ensure_tree(context.identity).await?;
            let mut tree = root.lock().await?;
            require_open(&tree, &context)?;
            let node = tree
                .nodes
                .get(&args.agent_id)
                .ok_or_else(|| store::error("unknown direct child"))?;
            let session = node
                .session
                .as_ref()
                .ok_or_else(|| store::error("child session is unavailable"))?
                .clone();
            let snapshot = session.snapshot();
            if snapshot.phase.is_active()
                || snapshot.queued_turns > 0
                || snapshot.pending_results > 0
            {
                return Err(store::error(
                    "child still has running, queued, or undelivered work",
                ));
            }
            session.close().await.map_err(store::error)?;
            let mut candidate = tree.clone();
            let node = candidate
                .nodes
                .remove(&args.agent_id)
                .ok_or_else(|| store::error("child disappeared"))?;
            match store::publish(&control.directory(), root.id, &candidate).await {
                Ok(()) => *tree = candidate,
                Err(store::SaveError::Unpublished(error)) => {
                    let restored = control
                        .inner
                        .runtime
                        .restore_children(&[node.identity])
                        .await;
                    let current = tree
                        .nodes
                        .get_mut(&args.agent_id)
                        .ok_or_else(|| store::error("child disappeared"))?;
                    match restored {
                        Ok(mut sessions) => {
                            current.session = sessions.pop();
                            if let Some(session) = &current.session {
                                control.route(&root, session.clone(), current.name.clone());
                            }
                            root.publish(&tree);
                            return Err(error);
                        }
                        Err(restore_error) => {
                            current.session = None;
                            tree.lifecycle = Lifecycle::Unavailable;
                            root.publish(&tree);
                            return Err(store::error(format!(
                                "{error}; cannot restore child: {restore_error}"
                            )));
                        }
                    }
                }
                Err(store::SaveError::Published(error)) => {
                    *tree = candidate;
                    tree.lifecycle = Lifecycle::Unavailable;
                    root.publish(&tree);
                    return Err(store::error(error));
                }
            }
            root.publish(&tree);
            control
                .inner
                .runtime
                .delete_child_session(node.identity)
                .await
                .map_err(store::error)?;
            Ok(RemovedAgent { agent: node.name })
        })
        .await
    }

    fn route(&self, root: &Arc<Root>, child: Session, name: String) {
        let weak = Arc::downgrade(&self.inner);
        let handle = Arc::downgrade(root);
        let stop = root.stop.clone();
        tokio::spawn(async move {
            let child_changes = child.changes();
            loop {
                let child_changed = child_changes.notified();
                tokio::pin!(child_changed);
                child_changed.as_mut().enable();
                let Some(root) = handle.upgrade() else {
                    break;
                };
                let root_changed = root.updates.notified();
                tokio::pin!(root_changed);
                root_changed.as_mut().enable();
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                let parent = inner.runtime.session(root.id);
                drop(inner);
                let parent_changes = parent
                    .as_ref()
                    .map(Session::changes)
                    .unwrap_or_else(|| Arc::new(Notify::new()));
                let parent_changed = parent_changes.notified();
                tokio::pin!(parent_changed);
                parent_changed.as_mut().enable();
                if stop.is_cancelled() || child.is_closed() {
                    break;
                }
                let outputs = match child.outputs().await {
                    Ok(outputs) => outputs,
                    Err(error) => {
                        root.delivery_failed(error).await;
                        break;
                    }
                };
                if let (Some(output), Some(parent)) = (
                    outputs.first(),
                    parent.as_ref().filter(|parent| !parent.is_closed()),
                ) {
                    let result = tokio::select! {
                        biased;
                        () = stop.cancelled() => break,
                        result = parent.submit(SessionInput::ChildResult { agent: name.clone(), result: output.clone() }) => result,
                    };
                    match result {
                        Ok(_) => {
                            if let Err(error) = child.acknowledge(output.id).await {
                                root.delivery_failed(error).await;
                                break;
                            }
                            root.settled.notify_waiters();
                            continue;
                        }
                        Err(ash_core::AshError::Session(
                            ash_core::SessionError::QueueFull | ash_core::SessionError::Closed,
                        )) => {}
                        Err(error) => {
                            root.delivery_failed(error).await;
                            break;
                        }
                    }
                }
                root.settled.notify_waiters();
                tokio::select! {
                    () = stop.cancelled() => break,
                    () = child_changed => {}
                    () = parent_changed => {}
                    () = root_changed => {}
                }
            }
            if weak.upgrade().is_none() && !child.is_closed() {
                let _ = child.close().await;
            }
        });
    }

    /// Wait until root and children have no running, queued, or undelivered work.
    pub async fn drain(&self, session: &Session) -> Result<(), ToolError> {
        let root = self.ensure_tree(session.identity()).await?;
        let session_changes = session.changes();
        loop {
            let changed = root.settled.notified();
            let session_changed = session_changes.notified();
            tokio::pin!(changed, session_changed);
            changed.as_mut().enable();
            session_changed.as_mut().enable();
            let tree = root.lock().await?;
            if let Some(error) = &tree.delivery_error {
                return Err(store::error(error));
            }
            if tree.lifecycle != Lifecycle::Open {
                return Err(store::error("collaboration is unavailable"));
            }
            if session.is_closed()
                || tree
                    .nodes
                    .values()
                    .filter_map(|node| node.session.as_ref())
                    .any(Session::is_closed)
            {
                return Err(store::error(
                    "a session closed before collaboration completed",
                ));
            }
            if !busy(session)
                && tree
                    .nodes
                    .values()
                    .filter_map(|node| node.session.as_ref())
                    .all(|session| !busy(session))
            {
                return Ok(());
            }
            drop(tree);
            tokio::select! {
                () = changed => {}
                () = session_changed => {}
                () = root.stop.cancelled() => return Err(store::error("collaboration has closed")),
            }
        }
    }

    #[must_use]
    pub fn view(&self, session: &Session) -> SessionView {
        let directory = session
            .identity()
            .is_root()
            .then(|| self.read_directory(session.id()))
            .flatten();
        SessionView {
            session: session.snapshot(),
            collaboration: directory.map(|directory| CollaborationView {
                lifecycle: directory.lifecycle,
                agents: directory
                    .agents
                    .iter()
                    .map(|(info, session)| ChildView {
                        info: Arc::clone(info),
                        session: session.as_ref().map(Session::snapshot),
                    })
                    .collect(),
            }),
        }
    }

    pub fn child_session(
        &self,
        parent: SessionIdentity,
        child: SessionId,
    ) -> Result<Session, ToolError> {
        let directory = self
            .read_directory(parent.root_id())
            .ok_or_else(|| store::error("collaboration is not loaded"))?;
        directory
            .agents
            .iter()
            .find(|(info, _)| {
                info.identity.id() == child && info.identity.parent_id() == Some(parent.id())
            })
            .and_then(|(_, session)| session.clone())
            .ok_or_else(|| store::error("session is not a loaded direct child"))
    }

    fn read_directory(&self, id: SessionId) -> Option<Arc<Directory>> {
        self.loaded_root(id)?
            .directory
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub async fn close(&self, id: SessionId) -> Result<(), ToolError> {
        let control = self.clone();
        run_command(async move {
            let Some(root) = control.loaded_root(id) else {
                return Ok(());
            };
            let sessions = {
                let mut state = root.state.lock().await;
                match &mut *state {
                    RootState::Loaded(tree) => {
                        tree.lifecycle = Lifecycle::Closing;
                        root.publish(tree);
                        tree.nodes
                            .values()
                            .filter_map(|node| node.session.clone())
                            .collect::<Vec<_>>()
                    }
                    RootState::Unloaded | RootState::Closed => Vec::new(),
                }
            };
            root.stop.cancel();
            let mut failures = Vec::new();
            for session in sessions {
                match session.close().await {
                    Ok(()) | Err(ash_core::AshError::Session(ash_core::SessionError::Closed)) => {}
                    Err(error) => failures.push(error.to_string()),
                }
            }
            if !failures.is_empty() {
                return Err(store::error(failures.join("; ")));
            }
            *root.state.lock().await = RootState::Closed;
            let mut roots = control
                .inner
                .roots
                .write()
                .unwrap_or_else(|error| error.into_inner());
            if roots
                .get(&id)
                .is_some_and(|current| Arc::ptr_eq(current, &root))
            {
                roots.remove(&id);
            }
            root.updates.notify_waiters();
            Ok(())
        })
        .await
    }

    pub async fn delete_session_tree(&self, root: SessionId) -> Result<usize, ToolError> {
        self.close(root).await?;
        let removed = self
            .inner
            .runtime
            .delete_session_tree(root)
            .await
            .map_err(store::error)?;
        match tokio::fs::remove_dir_all(store::directory(&self.directory(), root)).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(store::error(error)),
        }
        Ok(removed)
    }
}

fn upgrade(weak: &Weak<ControlInner>) -> Result<AgentControl, ToolError> {
    weak.upgrade()
        .map(|inner| AgentControl { inner })
        .ok_or_else(|| store::error("collaboration runtime is closed"))
}

fn busy(session: &Session) -> bool {
    let snapshot = session.snapshot();
    snapshot.phase.is_active()
        || snapshot.current_input.is_some()
        || snapshot.queued_turns > 0
        || snapshot.pending_results > 0
}

fn info(node: &Node) -> AgentInfo {
    let snapshot = node.session.as_ref().map(Session::snapshot);
    AgentInfo {
        id: node.identity.id(),
        agent: node.name.clone(),
        parent: Some("root".into()),
        profile: node.profile.clone(),
        state: snapshot
            .as_ref()
            .map_or(AgentState::Unavailable, |snapshot| snapshot.phase.into()),
        queued: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.queued_turns),
        pending_results: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.pending_results),
    }
}

fn require_open(tree: &Tree, context: &ToolContext) -> Result<(), ToolError> {
    if context.cancellation.is_cancelled() {
        return Err(ToolError::Cancelled);
    }
    if tree.lifecycle != Lifecycle::Open {
        return Err(store::error("collaboration is not open"));
    }
    Ok(())
}

fn validate_tree(tree: &Tree, root: SessionIdentity) -> Result<(), ToolError> {
    let mut names = BTreeSet::new();
    for (id, node) in &tree.nodes {
        if *id != node.identity.id()
            || node.identity.parent_id() != Some(root.id())
            || node.identity.root_id() != root.id()
            || node.name.trim().is_empty()
            || node.profile.trim().is_empty()
            || !names.insert(&node.name)
        {
            return Err(store::error("invalid collaboration tree"));
        }
    }
    Ok(())
}

fn nonempty(message: &str) -> Result<(), ToolError> {
    if message.trim().is_empty() {
        return Err(store::error("message cannot be empty"));
    }
    Ok(())
}

fn encode(value: impl serde::Serialize) -> Result<String, ToolError> {
    serde_json::to_string(&value).map_err(store::error)
}

async fn run_command<T: Send + 'static>(
    operation: impl std::future::Future<Output = Result<T, ToolError>> + Send + 'static,
) -> Result<T, ToolError> {
    tokio::spawn(operation).await.map_err(store::error)?
}
