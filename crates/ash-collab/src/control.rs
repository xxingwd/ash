use crate::{api::*, names, state::*, store, SubagentEvent, SubagentEventKind, SubagentState};
use ash_agent::{Agent, AgentSnapshot, Runtime};
use ash_core::{
    define_tool_with_timeout, with_tool_instructions, CancellationToken, SessionId,
    SessionIdentity, Tool, ToolContext, ToolError, ToolOutput, ToolTimeout,
};
use futures::StreamExt;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Weak},
};
use tokio::sync::{broadcast, Mutex, Notify};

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
    events: broadcast::Sender<SubagentEvent>,
}

impl WeakControl {
    pub fn upgrade(&self) -> Result<AgentControl, ToolError> {
        self.inner
            .upgrade()
            .map(|inner| AgentControl { inner })
            .ok_or_else(|| store::error("collaboration runtime is closed"))
    }
}

const COLLAB_TOOLS: &[&str] = &["agent", "message", "receive", "list"];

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
        tree.nodes.insert(
            id,
            Node {
                identity,
                name,
                definition: definition.snapshot(),
                started: false,
                line: Line::default(),
                session: Some(self.inner.runtime.start_at(&definition, identity)),
            },
        );
        match store::publish(&self.directory(), root, tree).await {
            Ok(()) => {}
            Err(store::SaveError::Unpublished(error)) => {
                tree.nodes.remove(&id);
                return Err(error);
            }
            Err(error @ store::SaveError::Published(_)) => {
                tree.closing = true;
                self.publish(root, id, tree);
                return Err(store::error(format!("{error}; agent retained and collaboration paused. Inspect list and restore before submitting more work; do not recreate it.", error = ToolError::from(error))));
            }
        }
        self.publish(root, id, tree);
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
        let (events, _) = broadcast::channel(256);
        Ok(Self {
            inner: Arc::new(ControlInner {
                runtime,
                definitions: catalog,
                trees: Mutex::new(BTreeMap::new()),
                updates: Notify::new(),
                events,
            }),
        })
    }

    fn downgrade(&self) -> WeakControl {
        WeakControl {
            inner: Arc::downgrade(&self.inner),
        }
    }
    pub fn events(&self) -> broadcast::Receiver<SubagentEvent> {
        self.inner.events.subscribe()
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

    fn restore_definition(&self, snapshot: &AgentSnapshot) -> Result<Agent, ToolError> {
        let name = snapshot
            .profile
            .as_ref()
            .ok_or_else(|| store::error("stored child lacks profile"))?
            .name();
        let base = self.definition(name)?;
        base.restore(&snapshot.clone().without_tools(COLLAB_TOOLS))
            .map_err(store::error)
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
        let incomplete = tree
            .nodes
            .values()
            .filter_map(|node| node.line.execution.as_ref())
            .map(|active| active.delivery.receiver)
            .collect::<BTreeSet<_>>();
        for node in tree.nodes.values_mut() {
            let definition = self.restore_definition(&node.definition)?;
            node.session = match self
                .inner
                .runtime
                .restore_child(&definition, node.identity)
                .await
                .map_err(store::error)?
            {
                Some(session) => Some(session),
                None if !node.started || incomplete.contains(&node.identity.id()) => {
                    Some(self.inner.runtime.start_at(&definition, node.identity))
                }
                None => {
                    return Err(store::error(format!(
                        "cannot restore completed child {}: its session record is missing",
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
        store::publish(&self.directory(), identity.root_id(), tree).await?;
        tree.closing = false;
        for node in tree.nodes.values() {
            self.publish(identity.root_id(), node.identity.id(), tree);
        }
        Ok(())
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
        if tree.closing {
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
            if let Some(active) = &tree.line(&target).execution {
                self.publish(root, active.delivery.receiver, tree);
            }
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
            let events = session.events();
            let mut turn = session.try_submit(input).map_err(store::error)?;
            turn.wait_started().await.map_err(store::error)?;
            Ok::<_, ToolError>((turn, events))
        }
        .await;
        match submission {
            Ok((turn, mut events)) => {
                let turn_id = turn.id();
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
                self.publish(root, delivery.receiver, tree);
                let weak = self.downgrade();
                let sender = delivery.receiver;
                let event_control = self.downgrade();
                let event_target = target;
                tokio::spawn(async move {
                    while let Some(event) = events.next().await {
                        if let Ok(event) = event {
                            let finished = matches!(&event, ash_core::SessionEvent::Finished { turn, .. } if turn.id == turn_id)
                                || matches!(&event, ash_core::SessionEvent::Discarded { turn_id: id, .. } if *id == turn_id);
                            let Ok(control) = event_control.upgrade() else {
                                break;
                            };
                            control
                                .forward_event(root, &event_target, execution_id, sender, event)
                                .await;
                            if finished {
                                break;
                            }
                        }
                    }
                });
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

    async fn forward_event(
        &self,
        root: SessionId,
        target: &SessionId,
        execution_id: SessionId,
        sender: SessionId,
        event: ash_core::SessionEvent,
    ) {
        let trees = self.inner.trees.lock().await;
        let Some(tree) = trees.get(&root) else {
            return;
        };
        if tree
            .line(target)
            .execution
            .as_ref()
            .is_some_and(|active| active.id == execution_id)
        {
            let _ = self.inner.events.send(SubagentEvent {
                parent_id: tree.nodes[&sender].identity.parent_id(),
                root_id: root,
                session_id: sender,
                name: label(tree, sender),
                kind: SubagentEventKind::Session(event),
            });
        }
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
                self.publish(root, completion.sender_id, tree);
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
        if let Some(completion) = tree.line(target).result.get() {
            self.publish(root, completion.sender_id, tree);
        }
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
                        state: "idle",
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
            if let Some(result) = tree.line(&target).result.get() {
                self.publish(context.identity.root_id(), result.sender_id, tree);
            }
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

    fn publish(&self, root: SessionId, id: SessionId, tree: &Tree) {
        if let Some(node) = tree.nodes.get(&id) {
            let _ = self.inner.events.send(node_event(tree, root, node));
        }
    }

    pub async fn snapshots(&self, root: SessionId) -> Result<Vec<SubagentEvent>, ToolError> {
        self.ensure_tree(SessionIdentity::root(root)).await?;
        let trees = self.inner.trees.lock().await;
        let tree = trees
            .get(&root)
            .ok_or_else(|| store::error("missing tree"))?;
        Ok(tree
            .nodes
            .values()
            .map(|node| node_event(tree, root, node))
            .collect())
    }

    pub async fn close(&self, root: SessionId) {
        {
            let mut trees = self.inner.trees.lock().await;
            if let Some(tree) = trees.get_mut(&root) {
                tree.closing = true;
                for line in tree.nodes.values_mut().map(|node| &mut node.line) {
                    if let Some(active) = &mut line.execution {
                        active.replacement = None;
                        active.cancellation.cancel();
                    }
                }
            }
        }
        self.wait_idle(root).await;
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
    if tree.closing {
        return Err(store::error("collaboration is closing"));
    }
    if identity.is_root() {
        return Ok(());
    }
    Err(store::error("only the root agent may create agents"))
}
fn direct_child(tree: &Tree, identity: SessionIdentity, id: SessionId) -> Result<&Node, ToolError> {
    tree.nodes.get(&id).filter(|node| node.identity.parent_id() == Some(identity.id())).ok_or_else(|| store::error("message/receive target must be a direct child; return your final answer to ask your parent for help"))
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
        profile: node
            .definition
            .profile
            .as_ref()
            .map(|profile| profile.name().into()),
        state: line_state(&node.line),
        unread: node.line.result.is_unread(),
        started: node.started,
    }
}

fn node_event(tree: &Tree, root: SessionId, node: &Node) -> SubagentEvent {
    let (stats, last_turn) = node
        .session
        .as_ref()
        .map(|session| session.statistics())
        .unwrap_or_default();
    SubagentEvent {
        parent_id: node.identity.parent_id(),
        root_id: root,
        session_id: node.identity.id(),
        name: label(tree, node.identity.id()),
        kind: SubagentEventKind::Snapshot {
            stats,
            last_turn,
            state: if node.line.execution.is_some() {
                SubagentState::Running
            } else {
                SubagentState::Idle
            },
        },
    }
}

fn label(tree: &Tree, id: SessionId) -> String {
    let node = &tree.nodes[&id];
    let role = node
        .definition
        .profile
        .as_ref()
        .map(|profile| profile.name())
        .unwrap_or("agent");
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
