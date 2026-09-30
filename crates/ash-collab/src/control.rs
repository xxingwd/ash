use crate::{api::*, names, state::*, store};
use ash_agent::{Agent, Runtime, Session};
use ash_core::{
    define_tool_with_timeout, with_tool_instructions, CancellationToken, ChildExecution, ChildView,
    CollaborationLifecycle, CollaborationView, SessionId, SessionIdentity, SessionView, Tool,
    ToolContext, ToolError, ToolOutput, ToolTimeout,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, RwLock, Weak},
};
use tokio::sync::{Mutex, Notify};

#[derive(Clone)]
pub struct AgentControl {
    inner: Arc<ControlInner>,
}
#[derive(Clone)]
struct WeakControl {
    inner: Weak<ControlInner>,
}
struct ControlInner {
    runtime: Runtime,
    definitions: BTreeMap<String, Agent>,
    trees: Mutex<BTreeMap<SessionId, Tree>>,
    updates: Notify,
    views: RwLock<BTreeMap<SessionId, Arc<Directory>>>,
}

struct Directory {
    lifecycle: CollaborationLifecycle,
    agents: Vec<ChildEntry>,
}

struct ChildEntry {
    identity: SessionIdentity,
    name: String,
    profile: String,
    execution: ChildExecution,
    unread: bool,
    started: bool,
    session: Option<Session>,
}

impl WeakControl {
    pub fn upgrade(&self) -> Result<AgentControl, ToolError> {
        self.inner
            .upgrade()
            .map(|inner| AgentControl { inner })
            .ok_or_else(|| store::error("collaboration runtime is closed"))
    }
}

const COLLAB_TOOLS: &[&str] = &["agent", "message", "receive", "list", "remove"];

impl AgentControl {
    async fn named_agent(
        &self,
        identity: SessionIdentity,
        name: &str,
    ) -> Result<SessionId, ToolError> {
        self.ensure_tree(identity).await?;
        let trees = self.inner.trees.lock().await;
        trees
            .get(&identity.root_id())
            .ok_or_else(|| store::error("missing tree"))?
            .agent_id(name)
    }

    async fn named_wait(
        &self,
        identity: SessionIdentity,
        args: names::ReceiveArgs,
    ) -> Result<WaitArgs, ToolError> {
        Ok(WaitArgs {
            agent_id: self.named_agent(identity, &args.agent).await?,
        })
    }

    pub async fn create(
        &self,
        context: ToolContext,
        args: AgentArgs,
    ) -> Result<CreatedAgent, ToolError> {
        let control = self.clone();
        run_command(async move { control.create_inner(context, args).await }).await
    }
    async fn create_inner(
        &self,
        context: ToolContext,
        args: AgentArgs,
    ) -> Result<CreatedAgent, ToolError> {
        if let Some(prompt) = &args.prompt {
            nonempty(prompt, "prompt")?;
        }
        let definition = self.definition(&args.profile)?;
        self.ensure_tree(context.identity).await?;
        let root = context.identity.root_id();
        let mut trees = self.inner.trees.lock().await;
        let tree = trees
            .get_mut(&root)
            .ok_or_else(|| store::error("missing tree"))?;
        require_root(tree, context.identity)?;
        if context.cancellation.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let identity = context.identity.child();
        let id = identity.id();
        let name = names::next_agent_name(tree);
        let session = self
            .inner
            .runtime
            .create_child(
                &definition.config(),
                identity,
                &ash_core::Input::user(args.prompt.as_deref().unwrap_or(&args.profile)),
            )
            .await
            .map_err(store::error)?;
        tree.nodes.insert(
            id,
            Node {
                identity,
                name,
                profile: args.profile.clone(),
                started: false,
                line: Line::default(),
                session: Some(session),
            },
        );
        match store::publish(&self.directory(), root, tree).await {
            Ok(()) => {}
            Err(store::SaveError::Unpublished(error)) => {
                if let Some(session) = tree.nodes.remove(&id).and_then(|node| node.session) {
                    if let Err(cleanup) = session.close().await {
                        tracing::warn!(%id, %cleanup, "cannot close unpublished child session");
                    }
                }
                if let Err(cleanup) =
                    tokio::fs::remove_file(self.directory().join(format!("{id}.jsonl"))).await
                {
                    tracing::warn!(%id, %cleanup, "cannot remove unpublished child record");
                }
                return Err(error);
            }
            Err(error @ store::SaveError::Published(_)) => {
                tree.lifecycle = Lifecycle::Unavailable;
                self.publish(root, tree);
                return Err(store::error(format!("{error}; agent retained and collaboration paused. Inspect list and restore before submitting more work; do not recreate it.", error = ToolError::from(error))));
            }
        }
        self.publish(root, tree);
        let mut start_error = None;
        if let Some(message) = args.prompt {
            if let Err(error) = self
                .start_locked(
                    tree,
                    root,
                    id,
                    Delivery {
                        id: SessionId::new().to_string(),
                        sender: context.identity.id(),
                        receiver: id,
                        message,
                    },
                )
                .await
            {
                let message =
                    format!("Agent was created but its initial task could not start: {error}");
                let completion = Completion::diagnostic(id, ExecutionStatus::Failed, &message);
                start_error = Some(match self.settle(tree, root, &id, completion).await {
                    Ok(()) => message,
                    Err(error) => format!("{message}; cannot persist failure diagnostic: {error}"),
                });
            }
        }
        Ok(CreatedAgent {
            info: node_info(tree, &tree.nodes[&id]),
            created: true,
            start_error,
        })
    }

    pub async fn message(
        &self,
        context: ToolContext,
        args: MessageArgs,
    ) -> Result<MessageAccepted, ToolError> {
        let control = self.clone();
        run_command(async move { control.message_inner(context, args).await }).await
    }

    pub async fn remove(
        &self,
        context: ToolContext,
        args: RemoveArgs,
    ) -> Result<RemovedAgent, ToolError> {
        let control = self.clone();
        run_command(async move { control.remove_inner(context, args).await }).await
    }
    pub fn new(runtime: Runtime, definitions: Vec<Agent>) -> Result<Self, ToolError> {
        let mut catalog = BTreeMap::new();
        for definition in definitions {
            let name = definition
                .profile()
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
        let child_runtime = runtime.clone();
        let runtime = runtime.with_initializer(move |config| {
            Ok(child_runtime
                .initialize(config)?
                .restrict_tools(COLLAB_TOOLS))
        });
        Ok(Self {
            inner: Arc::new(ControlInner {
                runtime,
                definitions: catalog,
                trees: Mutex::new(BTreeMap::new()),
                updates: Notify::new(),
                views: RwLock::new(BTreeMap::new()),
            }),
        })
    }

    fn downgrade(&self) -> WeakControl {
        WeakControl {
            inner: Arc::downgrade(&self.inner),
        }
    }
    fn directory(&self) -> PathBuf {
        self.inner.runtime.session_directory()
    }

    pub fn install_root(&self, base: Agent) -> Result<Agent, ToolError> {
        base.restrict_tools(COLLAB_TOOLS)
            .installing_tools(self.tools()?)
    }

    fn definition(&self, name: &str) -> Result<Agent, ToolError> {
        let definition = self.inner.definitions.get(name).ok_or_else(|| {
            store::error(format!(
                "unknown profile: {name}; available: {}",
                self.inner
                    .definitions
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })?;
        Ok(definition.clone().restrict_tools(COLLAB_TOOLS))
    }

    fn profile_catalog(&self) -> String {
        let profiles = self
            .inner
            .definitions
            .iter()
            .map(|(name, definition)| {
                format!(
                    "- {name}: {}",
                    definition
                        .profile()
                        .map(|profile| profile.description())
                        .unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!("Available agent profiles (default: default):\n{profiles}")
    }

    pub(crate) fn tools(&self) -> Result<Vec<Arc<dyn Tool>>, ToolError> {
        let mut tools = Vec::new();
        {
            let weak = self.downgrade();
            let tool = define_tool_with_timeout(
                "agent",
                "Create an independent direct child using a profile. Optional prompt starts its first task.",
                ToolTimeout::Disabled,
                move |ctx, args: AgentArgs| {
                    let weak = weak.clone();
                    async move {
                        let control = weak.upgrade()?;
                        encode(control.create(ctx, args).await?)
                    }
                },
            )?;
            tools.push(with_tool_instructions(tool, format!(
                "Keep the returned agent name. created=true means the instance exists; started=false means it has not begun executing. If start_error is present, receive its diagnostic before retrying the same instance; do not create a replacement. Names are stable throughout the session tree. Only the root creates agents. Children cannot create or manage other agents.\n\n{}", self.profile_catalog()
            )));
        }
        let weak = self.downgrade();
        let message = define_tool_with_timeout(
            "message", "Assign work to a direct child by name. Running work is interrupted before the replacement starts.",
            ToolTimeout::Disabled,
            move |ctx, args: names::MessageArgs| {
                let weak = weak.clone();
                async move {
                    let control = weak.upgrade()?;
                    let identity = ctx.identity;
                    let agent_id = control.named_agent(identity, &args.agent).await?;
                    encode(control.message(ctx, MessageArgs { agent_id, message: args.message }).await?)
                }
            },
        )?;
        tools.push(with_tool_instructions(
            message,
            include_str!("../prompt.md"),
        ));
        let weak = self.downgrade();
        tools.push(define_tool_with_timeout(
            "list", "List direct children and pending work, or inspect a direct child by name. Does not receive results.",
            ToolTimeout::Disabled,
            move |ctx, args: names::ListArgs| {
                let weak = weak.clone();
                async move {
                    let control = weak.upgrade()?;
                    let identity = ctx.identity;
                    let agent_id = match args.agent {
                        Some(name) => Some(control.named_agent(identity, &name).await?),
                        None => None,
                    };
                    encode(control.list(ctx, ListArgs { agent_id }).await?)
                }
            },
        )?);
        let weak = self.downgrade();
        let receive = define_tool_with_timeout(
            "receive", "Wait for a direct child to stop and receive its last message or diagnostic. Multiple receive calls in one response run concurrently and all results return together.",
            ToolTimeout::Disabled,
            move |ctx, args: names::ReceiveArgs| {
                let weak = weak.clone();
                async move {
                    let control = weak.upgrade()?;
                    let identity = ctx.identity;
                    let args = control.named_wait(identity, args).await?;
                    let received = control.wait(ctx, args).await?;
                    let receipt = received.result.as_ref().map(|result| ash_core::ToolReceipt {
                        id: result.message_id.clone(),
                    });
                    Ok::<_, ToolError>(ToolOutput {
                        text: encode(received)?,
                        receipt,
                        ..ToolOutput::default()
                    })
                }
            },
        )?;
        tools.push(Arc::new(ReceiveTool {
            tool: receive,
            control: self.downgrade(),
        }));
        let weak = self.downgrade();
        tools.push(define_tool_with_timeout(
            "remove", "Delete a stopped direct child and its saved session. Receive any unread result first; running work cannot be removed.",
            ToolTimeout::Disabled,
            move |ctx, args: names::RemoveArgs| {
                let weak = weak.clone();
                async move {
                    let control = weak.upgrade()?;
                    let agent_id = control.named_agent(ctx.identity, &args.agent).await?;
                    encode(control.remove(ctx, RemoveArgs { agent_id }).await?)
                }
            },
        )?);
        Ok(tools)
    }

    async fn ensure_tree(&self, identity: SessionIdentity) -> Result<(), ToolError> {
        let mut trees = self.inner.trees.lock().await;
        if trees.contains_key(&identity.root_id()) {
            return Ok(());
        }
        let mut tree = store::load(&self.directory(), identity.root_id())
            .await?
            .unwrap_or_default();
        validate_tree(&tree, identity.root_id())?;
        for node in tree.nodes.values_mut() {
            node.session = match self
                .inner
                .runtime
                .restore_child(node.identity)
                .await
                .map_err(store::error)?
            {
                Some(session) => Some(session),
                None => {
                    return Err(store::error(format!(
                        "cannot restore child {}: its session record is missing",
                        node.identity.id()
                    )))
                }
            };
            self.recover_line(
                &mut node.line,
                node.identity
                    .parent_id()
                    .ok_or_else(|| store::error("missing parent"))?,
            )
            .await?;
        }
        store::save(&self.directory(), identity.root_id(), &mut tree).await?;
        self.publish(identity.root_id(), &tree);
        trees.insert(identity.root_id(), tree);
        Ok(())
    }

    async fn recover_line(&self, line: &mut Line, owner: SessionId) -> Result<(), ToolError> {
        if let Some(active) = line.execution.take() {
            line.result = LastResult::Unread(Completion::diagnostic(
                active.delivery.receiver, ExecutionStatus::Interrupted,
                "Execution was interrupted by runtime shutdown. No input or external side effect was replayed. Inspect state before sending continuation.",
            ));
        } else if let LastResult::Read(result) = &line.result {
            if !self
                .inner
                .runtime
                .receipt_recorded(owner, &result.message_id)
                .await
                .map_err(store::error)?
            {
                line.result = LastResult::Unread(result.clone());
            }
        }
        Ok(())
    }

    pub async fn restore(&self, identity: SessionIdentity) -> Result<(), ToolError> {
        self.ensure_tree(identity).await?;
        let mut trees = self.inner.trees.lock().await;
        let tree = trees
            .get_mut(&identity.root_id())
            .ok_or_else(|| store::error("missing tree"))?;
        if tree.lifecycle == Lifecycle::Closing {
            return Err(store::error("collaboration is closing"));
        }
        let result = async {
            for node in tree.nodes.values_mut() {
                if node.session.as_ref().is_none_or(Session::is_closed) {
                    node.session = Some(
                        self.inner
                            .runtime
                            .restore_child(node.identity)
                            .await
                            .map_err(store::error)?
                            .ok_or_else(|| {
                                store::error(format!(
                                    "cannot restore child {}: its session record is missing",
                                    node.identity.id()
                                ))
                            })?,
                    );
                }
            }
            match store::publish(&self.directory(), identity.root_id(), tree).await {
                Ok(()) => tree.lifecycle = Lifecycle::Open,
                Err(error) => {
                    if matches!(error, store::SaveError::Published(_)) {
                        tree.lifecycle = Lifecycle::Unavailable;
                    }
                    return Err(error.into());
                }
            }
            Ok(())
        }
        .await;
        self.publish(identity.root_id(), tree);
        result
    }

    async fn message_inner(
        &self,
        context: ToolContext,
        args: MessageArgs,
    ) -> Result<MessageAccepted, ToolError> {
        nonempty(&args.message, "message")?;
        self.ensure_tree(context.identity).await?;
        let root = context.identity.root_id();
        let mut trees = self.inner.trees.lock().await;
        let tree = trees
            .get_mut(&root)
            .ok_or_else(|| store::error("missing tree"))?;
        if tree.lifecycle != Lifecycle::Open {
            return Err(store::error("collaboration is closing"));
        }
        if context.cancellation.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        direct_child(tree, context.identity, args.agent_id)?;
        let target = args.agent_id;
        let delivery = Delivery {
            id: SessionId::new().to_string(),
            sender: context.identity.id(),
            receiver: args.agent_id,
            message: args.message,
        };
        let action;
        if let Some(execution) = tree.line_mut(&target).execution.as_mut() {
            if execution.replacement.is_some() {
                return Err(store::error(
                    "previous replacement is still settling; resend after it starts",
                ));
            }
            execution.replacement = Some(delivery.clone());
            let cancellation = execution.cancellation.clone();
            if let Err(error) = store::save(&self.directory(), root, tree).await {
                if let Some(active) = &mut tree.line_mut(&target).execution {
                    active.replacement = None;
                }
                return Err(error);
            }
            cancellation.cancel();
            self.publish(root, tree);
            action = "replacement_accepted";
        } else {
            if tree.line(&target).result.is_unread() {
                return Err(store::error(format!(
                    "receive the previous result with {} before sending more work",
                    receive_hint(tree, &target)
                )));
            }
            self.start_locked(tree, root, target, delivery.clone())
                .await?;
            action = "accepted";
        }
        Ok(MessageAccepted {
            agent: tree.agent_name(target).into(),
            action,
            message_id: delivery.id,
        })
    }

    async fn remove_inner(
        &self,
        context: ToolContext,
        args: RemoveArgs,
    ) -> Result<RemovedAgent, ToolError> {
        self.ensure_tree(context.identity).await?;
        let root = context.identity.root_id();
        let mut trees = self.inner.trees.lock().await;
        let tree = trees
            .get_mut(&root)
            .ok_or_else(|| store::error("missing tree"))?;
        if tree.lifecycle != Lifecycle::Open {
            return Err(store::error("collaboration is closing"));
        }
        if context.cancellation.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let node = direct_child(tree, context.identity, args.agent_id)?;
        if node.line.execution.is_some() {
            return Err(store::error(
                "wait for the agent to stop before removing it",
            ));
        }
        if node.line.result.is_unread() {
            return Err(store::error(format!(
                "receive the previous result with {} before removing the agent",
                receive_hint(tree, &args.agent_id)
            )));
        }
        let session = node
            .session
            .as_ref()
            .ok_or_else(|| store::error("recipient session unavailable"))?;
        match session.close().await {
            Ok(()) | Err(ash_core::AshError::Session(ash_core::SessionError::Closed)) => {}
            Err(error) => return Err(store::error(format!("cannot close child session: {error}"))),
        }

        let mut node = tree
            .nodes
            .remove(&args.agent_id)
            .ok_or_else(|| store::error("missing child"))?;
        match store::publish(&self.directory(), root, tree).await {
            Ok(()) => {}
            Err(store::SaveError::Unpublished(error)) => {
                let recovery_failure = match self.inner.runtime.restore_child(node.identity).await {
                    Ok(Some(session)) => {
                        node.session = Some(session);
                        None
                    }
                    Ok(None) => Some("child session record is missing".to_string()),
                    Err(error) => Some(error.to_string()),
                };
                if recovery_failure.is_some() {
                    node.session = None;
                    tree.lifecycle = Lifecycle::Unavailable;
                }
                tree.nodes.insert(args.agent_id, node);
                self.publish(root, tree);
                return Err(match recovery_failure {
                    Some(failure) => store::error(format!(
                        "{error}; child restore failed: {failure}; collaboration paused"
                    )),
                    None => error,
                });
            }
            Err(error @ store::SaveError::Published(_)) => {
                tree.lifecycle = Lifecycle::Unavailable;
                self.publish(root, tree);
                return Err(store::error(format!(
                    "{error}; agent removal is published but durability is uncertain. Restore collaboration before submitting more work",
                    error = ToolError::from(error)
                )));
            }
        }
        self.publish(root, tree);
        self.inner
            .runtime
            .delete_child_session(node.identity)
            .await
            .map_err(|error| {
                store::error(format!(
                    "agent removed, but session record deletion could not be confirmed: {error}"
                ))
            })?;
        Ok(RemovedAgent { agent: node.name })
    }

    async fn start_locked(
        &self,
        tree: &mut Tree,
        root: SessionId,
        target: SessionId,
        delivery: Delivery,
    ) -> Result<(), ToolError> {
        let execution_id = SessionId::new();
        tree.line_mut(&target).execution = Some(Execution {
            failure: None,
            id: execution_id,
            delivery: delivery.clone(),
            replacement: None,
            cancellation: CancellationToken::new(),
        });
        if let Err(error) = store::save(&self.directory(), root, tree).await {
            tree.line_mut(&target).execution = None;
            return Err(error);
        }
        let submission = async {
            let input = Self::input(tree, &delivery)?;
            let session = tree.nodes[&delivery.receiver]
                .session
                .as_ref()
                .ok_or_else(|| store::error("recipient session unavailable"))?;
            let mut turn = session.try_submit(input).map_err(store::error)?;
            turn.wait_started().await.map_err(store::error)?;
            Ok::<_, ToolError>(turn)
        }
        .await;
        match submission {
            Ok(turn) => {
                tree.line_mut(&target)
                    .execution
                    .as_mut()
                    .ok_or_else(|| store::error("missing execution"))?
                    .cancellation = turn.cancellation_token();
                tree.nodes
                    .get_mut(&delivery.receiver)
                    .ok_or_else(|| store::error("missing recipient"))?
                    .started = true;
                let durable_start = store::save(&self.directory(), root, tree).await;
                if let Err(error) = durable_start {
                    if let Some(active) = &mut tree.line_mut(&target).execution {
                        active.failure = Some(format!("Cannot persist execution start: {error}"));
                        active.cancellation.cancel();
                    }
                }
                self.publish(root, tree);
                let weak = self.downgrade();
                let sender = delivery.receiver;
                tokio::spawn(async move {
                    let completion = match turn.wait().await {
                        Ok(turn) => Completion::from_turn(sender, Ok(&turn)),
                        Err(ash_core::AshError::Cancelled) => Completion::diagnostic(
                            sender,
                            ExecutionStatus::Cancelled,
                            "Agent was cancelled; existing side effects were not rolled back.",
                        ),
                        Err(error) => Completion::from_turn(sender, Err(error.to_string())),
                    };
                    if let Ok(control) = weak.upgrade() {
                        control.finish(root, target, execution_id, completion).await;
                    }
                });
            }
            Err(error) => {
                let completion = Completion::diagnostic(
                    delivery.receiver,
                    ExecutionStatus::Failed,
                    format!("Recipient could not start: {error}"),
                );
                self.settle(tree, root, &target, completion).await?;
            }
        }
        Ok(())
    }

    fn finish(
        &self,
        root: SessionId,
        target: SessionId,
        execution_id: SessionId,
        mut completion: Completion,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let mut trees = self.inner.trees.lock().await;
            let Some(tree) = trees.get_mut(&root) else {
                return;
            };
            let Some(active) = tree
                .line_mut(&target)
                .execution
                .take_if(|active| active.id == execution_id)
            else {
                return;
            };
            if let Some(error) = active.failure {
                completion =
                    Completion::diagnostic(completion.sender_id, ExecutionStatus::Failed, error);
            }
            let next = active.replacement;
            let result = if let Some(next) = next {
                self.start_locked(tree, root, target, next).await
            } else {
                let line = tree.line_mut(&target);
                line.result = LastResult::Unread(completion.clone());
                store::save(&self.directory(), root, tree).await
            };
            if let Err(error) = result {
                let line = tree.line_mut(&target);
                line.execution = None;
                line.result = LastResult::Unread(Completion::diagnostic(
                    completion.sender_id,
                    ExecutionStatus::Failed,
                    format!("Collaboration persistence or scheduling failed: {error}"),
                ));
                tracing::error!(%error, "collaboration stopped");
            }
            if tree.line(&target).execution.is_none() {
                self.publish(root, tree);
            }
            self.inner.updates.notify_waiters();
        })
    }

    async fn settle(
        &self,
        tree: &mut Tree,
        root: SessionId,
        target: &SessionId,
        completion: Completion,
    ) -> Result<(), ToolError> {
        let line = tree.line_mut(target);
        line.execution = None;
        line.result = LastResult::Unread(completion);
        let result = store::save(&self.directory(), root, tree).await;
        self.publish(root, tree);
        self.inner.updates.notify_waiters();
        result
    }

    fn input(tree: &Tree, delivery: &Delivery) -> Result<String, ToolError> {
        let node = &tree.nodes[&delivery.receiver];
        Ok(format!(
            "<collaboration_context>\n{}\n</collaboration_context>\n\n{}",
            json!({"agent":node.name,"parent":node.identity.parent_id().map(|id|tree.agent_name(id)),"sender":tree.agent_name(delivery.sender),"message_id":delivery.id}),
            delivery.message
        ))
    }

    pub async fn wait(&self, context: ToolContext, args: WaitArgs) -> Result<Received, ToolError> {
        self.ensure_tree(context.identity).await?;
        loop {
            if context.cancellation.is_cancelled() {
                return Err(ToolError::Cancelled);
            }
            let notified = self.inner.updates.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let trees = self.inner.trees.lock().await;
                let tree = trees
                    .get(&context.identity.root_id())
                    .ok_or_else(|| store::error("missing tree"))?;
                let target = wait_target(tree, context.identity, &args)?;
                if tree.line(&target).execution.is_none() {
                    let mut result = tree.line(&target).result.get().cloned();
                    let mut truncated = false;
                    if let Some(completion) = &mut result {
                        while serde_json::to_vec(completion).map_err(store::error)?.len() > 60_000 {
                            let limit = completion.message.len() / 2;
                            truncate(&mut completion.message, limit);
                            truncated = true;
                        }
                    }
                    return Ok(Received {
                        agent: tree.agent_name(target).into(),
                        result: result.map(|result| ReceivedMessage {
                            sender: tree.agent_name(result.sender_id).into(),
                            message_id: result.message_id,
                            source: result.source,
                            message: result.message,
                            status: result.status,
                        }),
                        truncated,
                    });
                }
            }
            context.run(notified).await?;
        }
    }

    async fn received(
        &self,
        context: ToolContext,
        args: WaitArgs,
        output: &ToolOutput,
    ) -> Result<(), ToolError> {
        let Some(receipt) = &output.receipt else {
            return Ok(());
        };
        let mut trees = self.inner.trees.lock().await;
        let tree = trees
            .get_mut(&context.identity.root_id())
            .ok_or_else(|| store::error("missing tree"))?;
        let target = wait_target(tree, context.identity, &args)?;
        let line = tree.line_mut(&target);
        if line
            .result
            .get()
            .is_some_and(|result| result.message_id == receipt.id)
        {
            let previous = line.result.clone();
            line.result.mark_read();
            if let Err(error) =
                store::save(&self.directory(), context.identity.root_id(), tree).await
            {
                tree.line_mut(&target).result = previous;
                return Err(error);
            }
            self.publish(context.identity.root_id(), tree);
        }
        Ok(())
    }

    pub async fn pending(&self, identity: SessionIdentity) -> Result<Vec<PendingWork>, ToolError> {
        self.ensure_tree(identity).await?;
        let trees = self.inner.trees.lock().await;
        let tree = trees
            .get(&identity.root_id())
            .ok_or_else(|| store::error("missing tree"))?;
        if !identity.is_root()
            && !tree
                .nodes
                .get(&identity.id())
                .is_some_and(|node| node.identity == identity)
        {
            return Err(store::error("caller is not in this collaboration"));
        }
        Ok(pending_work(tree, identity.id()))
    }

    pub async fn list(&self, context: ToolContext, args: ListArgs) -> Result<Listing, ToolError> {
        self.ensure_tree(context.identity).await?;
        let trees = self.inner.trees.lock().await;
        let tree = trees
            .get(&context.identity.root_id())
            .ok_or_else(|| store::error("missing tree"))?;
        if let Some(id) = args.agent_id {
            let node = visible_node(tree, context.identity, id)?;
            return Ok(Listing::Agent(node_info(tree, node)));
        }
        Ok(Listing::Children {
            agent: tree.agent_name(context.identity.id()).into(),
            parent: context
                .identity
                .parent_id()
                .map(|id| tree.agent_name(id).into()),
            agents: tree
                .nodes
                .values()
                .filter(|node| node.identity.parent_id() == Some(context.identity.id()))
                .map(|node| node_info(tree, node))
                .collect(),
            pending: pending_work(tree, context.identity.id())
                .into_iter()
                .map(|work| NamedPendingWork {
                    owner: tree.agent_name(work.owner_id).into(),
                    agent: tree.agent_name(work.agent_id).into(),
                    state: work.state,
                })
                .collect(),
        })
    }

    fn publish(&self, root: SessionId, tree: &Tree) {
        let directory = Directory {
            lifecycle: tree.lifecycle,
            agents: tree
                .nodes
                .values()
                .map(|node| ChildEntry {
                    identity: node.identity,
                    name: label(node),
                    profile: node.profile.clone(),
                    execution: match &node.line.execution {
                        Some(active) if active.replacement.is_some() => ChildExecution::Replacing,
                        Some(_) => ChildExecution::Running,
                        None => ChildExecution::Idle,
                    },
                    unread: node.line.result.is_unread(),
                    started: node.started,
                    session: node.session.clone(),
                })
                .collect(),
        };
        self.inner
            .views
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .insert(root, Arc::new(directory));
    }

    /// Read display state without loading a tree or taking its persistence lock.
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
                    .map(|entry| ChildView {
                        identity: entry.identity,
                        name: entry.name.clone(),
                        profile: entry.profile.clone(),
                        execution: entry.execution,
                        unread: entry.unread,
                        started: entry.started,
                        session: entry.session.as_ref().map(Session::snapshot),
                    })
                    .collect(),
            }),
        }
    }

    /// Access a loaded direct child without restoring it or waiting for persistence.
    /// Its events can be observed without changing the selected execution session.
    pub fn child_session(
        &self,
        parent: SessionIdentity,
        child: SessionId,
    ) -> Result<Session, ToolError> {
        let directory = self
            .read_directory(parent.root_id())
            .ok_or_else(|| store::error("collaboration is not loaded"))?;
        let entry = directory
            .agents
            .iter()
            .find(|entry| {
                entry.identity.id() == child && entry.identity.parent_id() == Some(parent.id())
            })
            .ok_or_else(|| store::error("session is not a loaded direct child"))?;
        entry
            .session
            .clone()
            .ok_or_else(|| store::error("child session is unavailable"))
    }

    fn read_directory(&self, root: SessionId) -> Option<Arc<Directory>> {
        self.inner
            .views
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(&root)
            .cloned()
    }

    pub async fn close(&self, root: SessionId) -> Result<(), ToolError> {
        let control = self.clone();
        run_command(async move { control.close_inner(root).await }).await
    }

    async fn close_inner(&self, root: SessionId) -> Result<(), ToolError> {
        let sessions = {
            let mut trees = self.inner.trees.lock().await;
            let Some(tree) = trees.get_mut(&root) else {
                return Ok(());
            };
            if tree.lifecycle == Lifecycle::Closing {
                return Err(store::error("collaboration is closing"));
            }
            tree.lifecycle = Lifecycle::Closing;
            for line in tree.nodes.values_mut().map(|node| &mut node.line) {
                if let Some(active) = &mut line.execution {
                    active.replacement = None;
                    active.cancellation.cancel();
                }
            }
            self.publish(root, tree);
            tree.nodes
                .values()
                .filter_map(|node| {
                    node.session
                        .clone()
                        .map(|session| (node.identity.id(), session))
                })
                .collect::<Vec<_>>()
        };
        self.wait_idle(root).await;
        let mut failure = None;
        for (id, session) in sessions {
            match session.close().await {
                Ok(()) | Err(ash_core::AshError::Session(ash_core::SessionError::Closed)) => {}
                Err(error) => {
                    failure.get_or_insert_with(|| {
                        store::error(format!("cannot close child session {id}: {error}"))
                    });
                }
            }
        }
        let mut trees = self.inner.trees.lock().await;
        if let Some(error) = failure {
            if let Some(tree) = trees.get_mut(&root) {
                tree.lifecycle = Lifecycle::Unavailable;
                self.publish(root, tree);
            }
            return Err(error);
        }
        trees.remove(&root);
        self.inner
            .views
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&root);
        Ok(())
    }

    /// Unload children, then remove personal logs and their coordination state.
    /// The caller must close the root Session first. A failed deletion can be retried.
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

    async fn wait_idle(&self, root: SessionId) {
        loop {
            let notified = self.inner.updates.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let trees = self.inner.trees.lock().await;
                if !trees.get(&root).is_some_and(|tree| {
                    tree.nodes
                        .values()
                        .any(|node| node.line.execution.is_some())
                }) {
                    break;
                }
            }
            notified.await;
        }
    }
}

struct ReceiveTool {
    tool: Arc<dyn Tool>,
    control: WeakControl,
}

#[async_trait::async_trait]
impl Tool for ReceiveTool {
    fn name(&self) -> &str {
        self.tool.name()
    }
    fn description(&self) -> &str {
        self.tool.description()
    }
    fn parameters_schema(&self) -> Value {
        self.tool.parameters_schema()
    }
    fn timeout(&self) -> ToolTimeout {
        ToolTimeout::Disabled
    }
    async fn execute(&self, context: ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        self.tool.execute(context, args).await
    }
    async fn committed(
        &self,
        context: ToolContext,
        args: &Value,
        output: &ToolOutput,
    ) -> Result<(), ToolError> {
        let control = self.control.upgrade()?;
        let args = control
            .named_wait(
                context.identity,
                serde_json::from_value(args.clone()).map_err(store::error)?,
            )
            .await?;
        control.received(context, args, output).await
    }
}

async fn run_command<T: Send + 'static>(
    operation: impl std::future::Future<Output = Result<T, ToolError>> + Send + 'static,
) -> Result<T, ToolError> {
    tokio::spawn(operation).await.map_err(store::error)?
}

fn pending_work(tree: &Tree, owner: SessionId) -> Vec<PendingWork> {
    let state = |line: &Line| {
        if line.execution.is_some() {
            Some(PendingState::Running)
        } else if line.result.is_unread() {
            Some(PendingState::Unread)
        } else {
            None
        }
    };
    let agents = tree.nodes.values().filter_map(|node| {
        let owner_id = node.identity.parent_id()?;
        (owner_id == owner).then_some(())?;
        Some(PendingWork {
            owner_id,
            agent_id: node.identity.id(),
            state: state(&node.line)?,
        })
    });
    agents.collect()
}

fn require_root(tree: &Tree, identity: SessionIdentity) -> Result<(), ToolError> {
    if tree.lifecycle != Lifecycle::Open {
        return Err(store::error("collaboration is closing"));
    }
    if identity.is_root() {
        return Ok(());
    }
    Err(store::error("only the root agent may create agents"))
}
fn direct_child(tree: &Tree, identity: SessionIdentity, id: SessionId) -> Result<&Node, ToolError> {
    tree.nodes
        .get(&id)
        .filter(|node| node.identity.parent_id() == Some(identity.id()))
        .ok_or_else(|| {
            store::error("target must be a direct child; return your final answer to ask your parent for help")
        })
}
fn visible_node(tree: &Tree, identity: SessionIdentity, id: SessionId) -> Result<&Node, ToolError> {
    tree.nodes
        .get(&id)
        .filter(|node| id == identity.id() || node.identity.parent_id() == Some(identity.id()))
        .ok_or_else(|| store::error("agent is not visible to caller"))
}

fn wait_target(
    tree: &Tree,
    identity: SessionIdentity,
    args: &WaitArgs,
) -> Result<SessionId, ToolError> {
    direct_child(tree, identity, args.agent_id)?;
    Ok(args.agent_id)
}
fn validate_tree(tree: &Tree, root: SessionId) -> Result<(), ToolError> {
    let mut names = BTreeSet::new();
    for (id, node) in &tree.nodes {
        if node.name.is_empty() || node.name == "root" || !names.insert(&node.name) {
            return Err(store::error("invalid or duplicate persisted agent name"));
        }
        if *id == root
            || *id != node.identity.id()
            || node.identity.root_id() != root
            || node.identity.parent_id() != Some(root)
        {
            return Err(store::error("invalid persisted child identity"));
        }
        let line = &node.line;
        if let Some(active) = &line.execution {
            for delivery in std::iter::once(&active.delivery).chain(active.replacement.iter()) {
                if delivery.receiver != *id || Some(delivery.sender) != node.identity.parent_id() {
                    return Err(store::error("invalid persisted execution recipient"));
                }
            }
        }
        if line
            .result
            .get()
            .is_some_and(|result| result.sender_id != *id)
        {
            return Err(store::error("invalid persisted result sender"));
        }
    }
    Ok(())
}
fn line_state(line: &Line) -> &'static str {
    match &line.execution {
        Some(active) if active.replacement.is_some() => "replacing",
        Some(_) => "running",
        None => "idle",
    }
}
fn node_info(tree: &Tree, node: &Node) -> AgentInfo {
    AgentInfo {
        id: node.identity.id(),
        agent: node.name.clone(),
        parent: node
            .identity
            .parent_id()
            .map(|id| tree.agent_name(id).into()),
        profile: node.profile.clone(),
        state: line_state(&node.line),
        unread: node.line.result.is_unread(),
        started: node.started,
    }
}

fn label(node: &Node) -> String {
    let role = &node.profile;
    format!("{role} {}{}", node.name, line_label(&node.line))
}

fn line_label(line: &Line) -> String {
    if let Some(active) = &line.execution {
        return if active.replacement.is_some() {
            " [replacing]".into()
        } else {
            String::new()
        };
    }
    let mut flags = Vec::new();
    if let Some(result) = line.result.get() {
        match result.status {
            ExecutionStatus::Stopped => {}
            ExecutionStatus::Failed => flags.push("failed"),
            ExecutionStatus::Cancelled => flags.push("cancelled"),
            ExecutionStatus::Truncated => flags.push("truncated"),
            ExecutionStatus::Interrupted => flags.push("interrupted"),
        }
    }
    if line.result.is_unread() {
        flags.push("unread");
    }
    if flags.is_empty() {
        String::new()
    } else {
        format!(" [{}]", flags.join(", "))
    }
}
fn receive_hint(tree: &Tree, target: &SessionId) -> String {
    format!("receive(agent={})", tree.agent_name(*target))
}
fn nonempty(value: &str, name: &str) -> Result<(), ToolError> {
    if value.trim().is_empty() {
        Err(store::error(format!("{name} cannot be empty")))
    } else {
        Ok(())
    }
}
fn encode(value: impl serde::Serialize) -> Result<String, ToolError> {
    serde_json::to_string(&value).map_err(store::error)
}
fn truncate(text: &mut String, limit: usize) {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str("\n[truncated]");
}

#[cfg(test)]
mod view_tests {
    use super::*;
    use ash_core::{
        ModelClient, ModelId, ModelRequest, ModelStream, ProtocolError, SessionEvent, SessionPhase,
    };
    use futures::StreamExt;
    use std::time::Duration;

    struct PendingModel;

    impl ModelClient for PendingModel {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            Ok(Box::pin(futures::stream::pending()))
        }
    }

    fn setup(directory: &std::path::Path) -> (AgentControl, Session) {
        let agent = Agent::new(ModelId::new("test"), vec![])
            .with_profile(
                ash_agent::Profile::parse("default", "---\ndescription: worker\n---\nWorker")
                    .unwrap(),
            )
            .unwrap();
        let base = agent.clone();
        let runtime = Runtime::new(Arc::new(PendingModel), directory, move |config| {
            base.clone().configure(config)
        });
        let session = runtime.start(&agent.config()).unwrap();
        (AgentControl::new(runtime, vec![agent]).unwrap(), session)
    }

    #[tokio::test]
    async fn queries_do_not_load_disk_or_wait_for_the_business_lock() {
        let directory = tempfile::tempdir().unwrap();
        let (control, session) = setup(directory.path());
        let state_directory = store::directory(directory.path(), session.id());
        std::fs::create_dir_all(&state_directory).unwrap();
        let path = state_directory.join("state.json");
        std::fs::write(&path, "invalid state").unwrap();
        let trees = control.inner.trees.lock().await;
        let query_control = control.clone();
        let query_session = session.clone();
        let child = session.identity().child();
        let query = tokio::task::spawn_blocking(move || {
            (
                query_control.view(&query_session),
                query_control.child_session(query_session.identity(), child.id()),
            )
        });
        let result = tokio::time::timeout(Duration::from_secs(1), query).await;
        drop(trees);
        let (view, child) = result.unwrap().unwrap();
        assert!(child.is_err());
        assert!(view.collaboration.is_none());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "invalid state");
        std::fs::remove_file(path).unwrap();
        control.restore(session.identity()).await.unwrap();
        let view = control.view(&session);
        assert!(view.collaboration.unwrap().agents.is_empty());
    }

    #[tokio::test]
    async fn queries_read_child_actor_state_without_republishing_the_directory() {
        let directory = tempfile::tempdir().unwrap();
        let (control, root) = setup(directory.path());
        let context = ToolContext {
            identity: root.identity(),
            cancellation: CancellationToken::new(),
            deadline: None,
        };
        let created = control
            .create(
                context,
                AgentArgs {
                    profile: "default".into(),
                    prompt: None,
                },
            )
            .await
            .unwrap();
        let child = control
            .child_session(root.identity(), created.info.id)
            .unwrap();
        assert!(control.child_session(child.identity(), child.id()).is_err());
        assert!(control.child_session(root.identity(), root.id()).is_err());
        assert!(control
            .child_session(SessionIdentity::root(SessionId::new()), child.id())
            .is_err());
        let mut events = child.events();
        let initial = control.view(&root);
        let mut turn = child.submit("work").await.unwrap();
        turn.wait_started().await.unwrap();
        assert!(
            matches!(events.next().await, Some(Ok(SessionEvent::Started(id))) if id == turn.id())
        );
        let trees = control.inner.trees.lock().await;
        let query_control = control.clone();
        let query_root = root.clone();
        let child_id = child.id();
        let query = tokio::task::spawn_blocking(move || {
            (
                query_control.view(&query_root),
                query_control.child_session(query_root.identity(), child_id),
            )
        });
        let result = tokio::time::timeout(Duration::from_secs(1), query).await;
        drop(trees);
        let (view, observed) = result.unwrap().unwrap();
        assert_eq!(observed.unwrap().id(), child.id());
        assert!(!root.is_closed());
        let agent = &view.collaboration.unwrap().agents[0];
        assert_eq!(agent.execution, ChildExecution::Idle);
        assert!(matches!(
            agent.session.as_ref().unwrap().phase,
            SessionPhase::Running { .. }
        ));
        assert_eq!(
            initial.collaboration.unwrap().agents[0]
                .session
                .as_ref()
                .unwrap()
                .phase,
            SessionPhase::Idle
        );
        assert!(control.view(&child).collaboration.is_none());
        child.cancel().await.unwrap();
        let _ = turn.wait().await;
        control.close(root.id()).await.unwrap();
        assert!(control.view(&root).collaboration.is_none());
        assert!(control.child_session(root.identity(), child.id()).is_err());
    }
}
