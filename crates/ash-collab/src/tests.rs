use crate::*;
use ash_agent::{Agent, Profile, Runtime};
use ash_core::{
    CancellationToken, ModelClient, ModelEvent, ModelId, ModelRequest, ModelStream, ProtocolError,
    SessionId, SessionIdentity, StopReason, ToolContext, ToolOutput,
};
use futures::{stream, StreamExt};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot};

type Request = (ModelRequest, oneshot::Sender<Vec<ModelEvent>>);
struct Model {
    requests: mpsc::UnboundedSender<Request>,
}
impl ModelClient for Model {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (send, receive) = oneshot::channel();
        self.requests.send((request, send)).unwrap();
        Ok(Box::pin(
            stream::once(async move { receive.await.unwrap_or_default().into_iter().map(Ok) })
                .flat_map(stream::iter),
        ))
    }
}
fn initialize(config: &ash_agent::AgentConfig) -> Result<Agent, ash_core::AshError> {
    let tools = ["read", "glob", "grep", "bash", "edit", "write", "webfetch"]
        .into_iter()
        .map(|name| ash_core::define_tool(name, name, |_, ()| async { Ok("ok") }).unwrap())
        .collect();
    Agent::new(ModelId::new("test"), tools).configure(config)
}

struct Harness {
    runtime: Runtime,
    control: AgentControl,
    root: SessionIdentity,
    requests: mpsc::UnboundedReceiver<Request>,
    _directory: tempfile::TempDir,
}
impl Harness {
    fn view(&self) -> ash_core::CollaborationView {
        let session = self
            .runtime
            .start_at(
                &Agent::new(ModelId::new("test"), vec![]).config(),
                self.root,
            )
            .unwrap();
        self.control.view(&session).collaboration.unwrap()
    }

    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let (send, requests) = mpsc::unbounded_channel();
        let runtime = Runtime::new(
            Arc::new(Model { requests: send }),
            directory.path(),
            initialize,
        );
        let definitions = Profile::builtins()
            .unwrap()
            .into_iter()
            .map(|profile| {
                let tools = ["read", "glob", "grep", "bash", "edit", "write", "webfetch"]
                    .into_iter()
                    .map(|name| {
                        ash_core::define_tool(name, name, |_, ()| async { Ok("ok") }).unwrap()
                    })
                    .collect();
                Agent::new(ModelId::new("test"), tools)
                    .with_profile(profile)
                    .unwrap()
            })
            .collect::<Vec<_>>();
        Self {
            runtime: runtime.clone(),
            control: AgentControl::new(runtime, definitions).unwrap(),
            root: SessionIdentity::root(SessionId::new()),
            requests,
            _directory: directory,
        }
    }
    async fn agent(&self, profile: &str) -> SessionId {
        let result = self
            .control
            .create(
                context(self.root),
                AgentArgs {
                    profile: profile.into(),
                    prompt: None,
                },
            )
            .await
            .unwrap();
        result.info.id
    }
    async fn next(&mut self) -> Request {
        tokio::time::timeout(Duration::from_secs(2), self.requests.recv())
            .await
            .unwrap()
            .unwrap()
    }
    async fn send(
        &self,
        agent: SessionId,
        message: &str,
    ) -> Result<MessageAccepted, ash_core::ToolError> {
        self.control
            .message(
                context(self.root),
                MessageArgs {
                    agent_id: agent,
                    message: message.into(),
                },
            )
            .await
    }
    async fn wait(&self, args: WaitArgs) -> Received {
        tokio::time::timeout(
            Duration::from_secs(2),
            self.control.wait(context(self.root), args),
        )
        .await
        .unwrap()
        .unwrap()
    }
    async fn receive(&self, args: WaitArgs) -> Value {
        let tool = self
            .control
            .tools()
            .unwrap()
            .into_iter()
            .find(|tool| tool.name() == "receive")
            .unwrap();
        let arguments = self.named(serde_json::to_value(&args).unwrap()).await;
        let mut output = tool
            .execute(context(self.root), arguments.clone())
            .await
            .unwrap();
        let display = value(&output.text);
        // Acknowledgement is independent of the user-facing text.
        output.text = "display can change".into();
        tool.committed(context(self.root), &arguments, &output)
            .await
            .unwrap();
        display
    }

    async fn named(&self, mut record: Value) -> Value {
        if let Some(id) = record.as_object_mut().unwrap().remove("agent_id") {
            let listing = self
                .control
                .list(
                    context(self.root),
                    ListArgs {
                        agent_id: Some(serde_json::from_value(id).unwrap()),
                    },
                )
                .await
                .unwrap();
            let Listing::Agent(agent) = listing else {
                panic!("expected child")
            };
            record["agent"] = agent.agent.into();
        }
        record
    }

    async fn call(&self, name: &str, arguments: Value) -> Result<Value, ash_core::ToolError> {
        let tool = self
            .control
            .tools()
            .unwrap()
            .into_iter()
            .find(|tool| tool.name() == name)
            .unwrap();
        let output = tool.execute(context(self.root), arguments.clone()).await?;
        tool.committed(context(self.root), &arguments, &output)
            .await?;
        Ok(value(&output.text))
    }
}
fn context(identity: SessionIdentity) -> ToolContext {
    ToolContext {
        identity,
        cancellation: CancellationToken::new(),
        deadline: None,
    }
}
fn value(value: &(impl serde::Serialize + ?Sized)) -> Value {
    match serde_json::to_value(value).unwrap() {
        Value::String(text) => serde_json::from_str(&text).unwrap(),
        value => value,
    }
}
fn agent_wait(id: SessionId) -> WaitArgs {
    WaitArgs { agent_id: id }
}
fn complete(send: oneshot::Sender<Vec<ModelEvent>>, message: &str) {
    let _ = send.send(vec![
        ModelEvent::Text(message.into()),
        ModelEvent::Stop(StopReason::EndTurn),
    ]);
}

#[test]
fn completion_selects_last_text_and_preserves_execution_diagnostics() {
    use ash_core::{Input, Item, Step, ToolCall, ToolCallId, Turn, TurnId, TurnResult};
    let sender = SessionId::new();
    let mut turn = Turn {
        id: TurnId::new(),
        input: Input::user("task"),
        steps: vec![Arc::new(Step {
            items: vec![
                Item::Text("progress".into()),
                Item::ToolCall(ToolCall {
                    id: ToolCallId::new(),
                    name: "read".into(),
                    arguments: json!({}),
                    result: Ok(ToolOutput::from("private tool output")),
                }),
                Item::Text("final answer".into()),
                Item::Thought {
                    text: "private thought".into(),
                    elapsed_seconds: 0,
                },
            ],
        })],
        result: TurnResult::Stopped(StopReason::EndTurn),
        stats: Default::default(),
    };
    let result = Completion::from_turn(sender, Ok(&turn));
    assert_eq!(result.message, "final answer");
    assert_eq!(result.source, MessageSource::Agent);
    for (end, expected) in [
        (
            TurnResult::Failed("failure".into()),
            ExecutionStatus::Failed,
        ),
        (TurnResult::Cancelled, ExecutionStatus::Cancelled),
        (TurnResult::Truncated, ExecutionStatus::Truncated),
        (
            TurnResult::Stopped(StopReason::MaxTokens),
            ExecutionStatus::Truncated,
        ),
    ] {
        turn.result = end;
        let result = Completion::from_turn(sender, Ok(&turn));
        assert_eq!(result.status, expected);
        assert_eq!(result.source, MessageSource::Runtime);
        assert!(result.message.contains("final answer"));
        assert!(!result.message.contains("private"));
    }
    turn.steps.clear();
    turn.result = TurnResult::Stopped(StopReason::EndTurn);
    assert_eq!(
        Completion::from_turn(sender, Ok(&turn)).source,
        MessageSource::Runtime
    );
}

#[tokio::test]
async fn unstarted_creation_receipt_reports_success_without_ambiguous_acceptance() {
    let harness = Harness::new();
    let receipt = value(
        &harness
            .control
            .create(
                context(harness.root),
                AgentArgs {
                    profile: "review".into(),
                    prompt: None,
                },
            )
            .await
            .unwrap(),
    );
    assert_eq!(receipt["created"], true);
    assert_eq!(receipt["started"], false);
    assert!(receipt.get("accepted").is_none());
    let listing = value(
        &harness
            .control
            .list(context(harness.root), ListArgs { agent_id: None })
            .await
            .unwrap(),
    );
    assert_eq!(listing["agents"].as_array().unwrap().len(), 1);
    assert_eq!(listing["agents"][0]["agent"], receipt["agent"]);
}

#[tokio::test]
async fn five_tools_and_unstarted_children_do_not_inherit_parent_role() {
    let mut harness = Harness::new();
    let mut names = harness
        .control
        .tools()
        .unwrap()
        .iter()
        .map(|tool| tool.name().to_string())
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(names, ["agent", "list", "message", "receive", "remove"]);
    let agent = harness.agent("review").await;
    assert!(value(&harness.wait(agent_wait(agent)).await)["result"].is_null());
    assert!(harness.requests.try_recv().is_err());
    harness.send(agent, "review").await.unwrap();
    let (request, send) = harness.next().await;
    assert!(request
        .system
        .unwrap()
        .contains(Profile::builtin("review").unwrap().instructions()));
    assert!(!request
        .tools
        .iter()
        .any(|tool| matches!(tool.name.as_str(), "edit" | "write")));
    complete(send, "reviewed");
    assert_eq!(
        harness.receive(agent_wait(agent)).await["result"]["message"],
        "reviewed"
    );
}

#[tokio::test]
async fn the_same_runtime_applies_root_and_child_policy_on_create_restore_and_fork() {
    let mut harness = Harness::new();
    let runtime = harness.control.runtime();
    let mut config = Agent::new(ModelId::new("role-model"), vec![]).config();
    config.profile = Some(Profile::builtin("review").unwrap());
    let root = runtime.start(&config).unwrap();
    let child = runtime.start_child(&config, root.identity()).unwrap();
    let root_turn = root.submit("root").await.unwrap();
    let (request, reply) = harness.next().await;
    assert_eq!(request.model.as_str(), "role-model");
    assert!(request.tools.iter().any(|tool| tool.name == "agent"));
    complete(reply, "root done");
    let turn = root_turn.wait().await.unwrap();

    let child_turn = child.submit("child").await.unwrap();
    let (request, reply) = harness.next().await;
    assert_eq!(request.model.as_str(), "role-model");
    assert!(!request.tools.iter().any(
        |tool| ["agent", "message", "receive", "list", "remove"].contains(&tool.name.as_str())
    ));
    complete(reply, "child done");
    child_turn.wait().await.unwrap();
    child.close().await.unwrap();
    let restored_child = runtime
        .restore_child(child.identity())
        .await
        .unwrap()
        .unwrap();
    let child_turn = restored_child.submit("child restored").await.unwrap();
    let (request, reply) = harness.next().await;
    assert!(!request.tools.iter().any(|tool| tool.name == "agent"));
    complete(reply, "restored");
    child_turn.wait().await.unwrap();
    restored_child.close().await.unwrap();

    let fork = root.fork_at(turn.id).await.unwrap().unwrap().session;
    let fork_turn = fork.submit("fork").await.unwrap();
    let (request, reply) = harness.next().await;
    assert!(request.tools.iter().any(|tool| tool.name == "agent"));
    complete(reply, "fork done");
    fork_turn.wait().await.unwrap();
    fork.close().await.unwrap();
    root.close().await.unwrap();
    let restored = runtime.resume(root.id()).await.unwrap().unwrap();
    let restored_turn = restored.submit("root restored").await.unwrap();
    let (request, reply) = harness.next().await;
    assert!(request.tools.iter().any(|tool| tool.name == "agent"));
    assert_eq!(request.model.as_str(), "role-model");
    complete(reply, "root restored");
    restored_turn.wait().await.unwrap();
    restored.close().await.unwrap();
}

#[tokio::test]
async fn a_child_skill_cannot_reinstall_collaboration_from_the_parent_catalog() {
    let mut harness = Harness::new();
    let skill = ash_core::define_tool("skill", "install", |_, _: Value| async {
        Ok(ToolOutput {
            text: "installed".into(),
            installed_tools: vec!["agent".into()],
            ..ToolOutput::default()
        })
    })
    .unwrap();
    let agent = ash_core::define_tool("agent", "parent capability", |_, (): ()| async {
        Ok("created")
    })
    .unwrap();
    let base = Agent::new(ModelId::new("test"), vec![skill, agent]);
    let definition = base
        .clone()
        .with_profile(Profile::parse("default", "---\ndescription: worker\n---\nWorker").unwrap())
        .unwrap();
    let config = base.config();
    let runtime = harness
        .runtime
        .clone()
        .with_initializer(move |config, _| base.clone().configure(config));
    let control = AgentControl::new(runtime, vec![definition]).unwrap();
    let child = control
        .runtime()
        .start_child(&config, harness.root)
        .unwrap();
    let turn = child.submit("install a capability").await.unwrap();
    let (request, reply) = harness.next().await;
    assert!(!request.tools.iter().any(|tool| tool.name == "agent"));
    reply
        .send(vec![
            ModelEvent::ToolCall {
                id: ash_core::ToolCallId::new(),
                name: "skill".into(),
                arguments: "{}".into(),
            },
            ModelEvent::Stop(StopReason::EndTurn),
        ])
        .unwrap();
    let (request, reply) = harness.next().await;
    assert!(!request.tools.iter().any(|tool| tool.name == "agent"));
    complete(reply, "done");
    let turn = turn.wait().await.unwrap();
    assert!(turn.steps[0]
        .tool_calls()
        .next()
        .unwrap()
        .result
        .as_ref()
        .unwrap_err()
        .contains("unregistered capability tool: agent"));
    child.close().await.unwrap();
}

#[tokio::test]
async fn remove_deletes_idle_child_and_updates_the_view() {
    let harness = Harness::new();
    let id = harness.agent("default").await;
    let name = harness.named(json!({"agent_id": id})).await["agent"]
        .as_str()
        .unwrap()
        .to_string();
    let path = harness._directory.path().join(format!("{id}.jsonl"));
    assert!(path.exists());

    assert_eq!(
        harness
            .call("remove", json!({"agent": name}))
            .await
            .unwrap(),
        json!({"agent": name})
    );
    assert!(!path.exists());
    assert!(harness.call("list", json!({})).await.unwrap()["agents"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(harness.view().agents.is_empty());
}

#[tokio::test]
async fn remove_rejects_running_and_unread_children() {
    let mut harness = Harness::new();
    let id = harness.agent("default").await;
    let name = harness.named(json!({"agent_id": id})).await["agent"]
        .as_str()
        .unwrap()
        .to_string();
    harness.send(id, "work").await.unwrap();
    let (_, reply) = harness.next().await;
    assert!(harness
        .call("remove", json!({"agent": name}))
        .await
        .unwrap_err()
        .to_string()
        .contains("wait for the agent to stop"));
    complete(reply, "done");
    harness.wait(agent_wait(id)).await;
    assert!(harness
        .call("remove", json!({"agent": name}))
        .await
        .unwrap_err()
        .to_string()
        .contains("receive the previous result"));
    harness.receive(agent_wait(id)).await;
    harness
        .call("remove", json!({"agent": name}))
        .await
        .unwrap();
}

#[tokio::test]
async fn failed_remove_publication_restores_child_session() {
    let mut harness = Harness::new();
    let id = harness.agent("default").await;
    let name = harness.named(json!({"agent_id": id})).await["agent"]
        .as_str()
        .unwrap()
        .to_string();
    store::faults::fail_after(
        harness._directory.path(),
        store::faults::Phase::BeforePublish,
        0,
    );
    assert!(harness
        .call("remove", json!({"agent": name}))
        .await
        .is_err());
    assert!(harness
        ._directory
        .path()
        .join(format!("{id}.jsonl"))
        .exists());
    assert!(matches!(
        harness.view().agents[0].session.as_ref().unwrap().phase,
        ash_core::SessionPhase::Idle
    ));
    harness.send(id, "still available").await.unwrap();
    complete(harness.next().await.1, "done");
    harness.receive(agent_wait(id)).await;
}

#[tokio::test]
async fn failed_removal_recovery_is_visible_as_an_unavailable_child() {
    let harness = Harness::new();
    let id = harness.agent("default").await;
    std::fs::remove_file(harness._directory.path().join(format!("{id}.jsonl"))).unwrap();
    store::faults::fail_after(
        harness._directory.path(),
        store::faults::Phase::BeforePublish,
        0,
    );
    assert!(harness
        .control
        .remove(context(harness.root), RemoveArgs { agent_id: id })
        .await
        .is_err());
    let view = harness.view();
    assert_eq!(
        view.lifecycle,
        ash_core::CollaborationLifecycle::Unavailable
    );
    assert_eq!(view.agents.len(), 1);
    assert_eq!(view.agents[0].identity.id(), id);
    assert!(view.agents[0].session.is_none());
    assert!(harness.control.child_session(harness.root, id).is_err());
    assert!(!harness
        ._directory
        .path()
        .join(format!("{id}.jsonl"))
        .exists());
}

#[tokio::test]
async fn uncertain_remove_publication_keeps_child_record_for_recovery() {
    let harness = Harness::new();
    let id = harness.agent("default").await;
    let name = harness.named(json!({"agent_id": id})).await["agent"]
        .as_str()
        .unwrap()
        .to_string();
    let path = harness._directory.path().join(format!("{id}.jsonl"));
    store::faults::fail_after(
        harness._directory.path(),
        store::faults::Phase::AfterPublish,
        0,
    );

    let error = harness
        .call("remove", json!({"agent": name}))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("durability is uncertain"));
    assert!(path.exists());
    assert!(harness.view().agents.is_empty());
    assert_eq!(
        harness.view().lifecycle,
        ash_core::CollaborationLifecycle::Unavailable
    );
    assert!(harness.call("agent", json!({})).await.is_err());

    harness.control.restore(harness.root).await.unwrap();
    assert!(harness.view().agents.is_empty());
}

#[tokio::test]
async fn wait_result_is_received_only_after_tool_result_commit() {
    let mut harness = Harness::new();
    let agent = harness.agent("default").await;
    harness.send(agent, "first").await.unwrap();
    complete(harness.next().await.1, "first result");
    let original = harness.wait(agent_wait(agent)).await;
    assert!(harness
        .send(agent, "second")
        .await
        .unwrap_err()
        .to_string()
        .contains("receive"));
    harness
        .control
        .list(context(harness.root), ListArgs { agent_id: None })
        .await
        .unwrap();
    assert!(harness.send(agent, "second").await.is_err());
    let received = harness.receive(agent_wait(agent)).await;
    assert_eq!(received, harness.named(value(&original)).await);
    assert_eq!(harness.receive(agent_wait(agent)).await, received);
    harness.send(agent, "second").await.unwrap();
    complete(harness.next().await.1, "second result");
    assert_eq!(
        harness.receive(agent_wait(agent)).await["result"]["message"],
        "second result"
    );
}

#[tokio::test]
async fn running_replacement_keeps_wait_on_the_continuous_work_line() {
    let mut harness = Harness::new();
    let agent = harness.agent("default").await;
    harness.send(agent, "old").await.unwrap();
    let (_, old) = harness.next().await;
    let control = harness.control.clone();
    let root = harness.root;
    let waiting = tokio::spawn(async move {
        control
            .wait(context(root), agent_wait(agent))
            .await
            .unwrap()
    });
    harness.send(agent, "replacement").await.unwrap();
    let (request, replacement) = harness.next().await;
    assert!(request
        .context
        .current()
        .unwrap()
        .0
        .text()
        .contains("replacement"));
    assert!(!waiting.is_finished());
    complete(old, "late old result");
    complete(replacement, "new result");
    let result = tokio::time::timeout(Duration::from_secs(2), waiting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(value(&result)["result"]["message"], "new result");
}

#[tokio::test]
async fn cancelling_wait_does_not_cancel_the_target() {
    let mut harness = Harness::new();
    let agent = harness.agent("default").await;
    harness.send(agent, "task").await.unwrap();
    let (_, send) = harness.next().await;
    let ctx = context(harness.root);
    ctx.cancellation.cancel();
    assert!(harness.control.wait(ctx, agent_wait(agent)).await.is_err());
    complete(send, "still completed");
    assert_eq!(
        harness.receive(agent_wait(agent)).await["result"]["message"],
        "still completed"
    );
}

#[tokio::test]
async fn old_delivery_commit_cannot_clear_a_new_unread_result() {
    let mut harness = Harness::new();
    let agent = harness.agent("default").await;
    harness.send(agent, "first").await.unwrap();
    complete(harness.next().await.1, "first");
    let old = harness.receive(agent_wait(agent)).await;
    harness.send(agent, "second").await.unwrap();
    complete(harness.next().await.1, "second");
    harness.wait(agent_wait(agent)).await;
    let tool = harness
        .control
        .tools()
        .unwrap()
        .into_iter()
        .find(|tool| tool.name() == "receive")
        .unwrap();
    tool.committed(
        context(harness.root),
        &harness
            .named(serde_json::to_value(agent_wait(agent)).unwrap())
            .await,
        &ToolOutput::from(old.to_string()),
    )
    .await
    .unwrap();
    assert!(harness.send(agent, "third").await.is_err());
    harness.receive(agent_wait(agent)).await;
}

#[test]
fn agent_schema_rejects_old_names_and_invalid_profiles() {
    assert!(serde_json::from_value::<AgentArgs>(json!({"name":"old","message":"old"})).is_err());
    assert!(serde_json::from_value::<AgentArgs>(json!({"profile":null})).is_err());
    assert_eq!(
        serde_json::from_value::<AgentArgs>(json!({}))
            .unwrap()
            .profile,
        "default"
    );
    let schema = serde_json::to_value(schemars::schema_for!(crate::names::MessageArgs)).unwrap();
    assert!(schema["properties"].get("agent").is_some());
    assert!(schema["properties"].get("agent_id").is_none());
    let schema = serde_json::to_value(schemars::schema_for!(crate::names::RemoveArgs)).unwrap();
    assert!(schema["properties"].get("agent").is_some());
    assert!(schema["properties"].get("agent_id").is_none());
}

#[tokio::test]
async fn failed_replacement_commit_keeps_the_original_execution() {
    let mut harness = Harness::new();
    let agent = harness.agent("default").await;
    harness.send(agent, "original").await.unwrap();
    let (_, original) = harness.next().await;
    let temporary = harness
        ._directory
        .path()
        .join("collab")
        .join(harness.root.id().to_string())
        .join("state.tmp");
    tokio::fs::create_dir(&temporary).await.unwrap();
    assert!(harness.send(agent, "not accepted").await.is_err());
    assert_eq!(
        harness.view().agents[0].execution,
        ash_core::ChildExecution::Running
    );
    tokio::fs::remove_dir(&temporary).await.unwrap();
    complete(original, "original completed");
    assert_eq!(
        harness.receive(agent_wait(agent)).await["result"]["message"],
        "original completed"
    );
    assert!(harness.requests.try_recv().is_err());
}

#[tokio::test]
async fn published_replacement_is_not_rolled_back_and_pauses_new_work() {
    let mut harness = Harness::new();
    let agent = harness.agent("default").await;
    harness.send(agent, "original").await.unwrap();
    let (_, original) = harness.next().await;
    store::faults::fail_after(
        harness._directory.path(),
        store::faults::Phase::AfterPublish,
        0,
    );
    harness.send(agent, "replacement").await.unwrap();
    drop(original);
    let (_, replacement) = harness.next().await;
    assert!(harness.send(agent, "new work").await.is_err());
    complete(replacement, "replacement completed");
    assert_eq!(
        harness.receive(agent_wait(agent)).await["result"]["message"],
        "replacement completed"
    );
    harness.control.restore(harness.root).await.unwrap();
    harness.send(agent, "after restore").await.unwrap();
    complete(harness.next().await.1, "done");
    harness.receive(agent_wait(agent)).await;
}

#[tokio::test]
async fn published_start_completion_and_receipt_keep_memory_and_disk_in_agreement() {
    let mut harness = Harness::new();
    let agent = harness.agent("default").await;
    for stage in 0..3 {
        if stage == 0 {
            store::faults::fail_after(
                harness._directory.path(),
                store::faults::Phase::AfterPublish,
                0,
            );
        }
        harness.send(agent, "task").await.unwrap();
        let (_, response) = harness.next().await;
        if stage == 1 {
            store::faults::fail_after(
                harness._directory.path(),
                store::faults::Phase::AfterPublish,
                0,
            );
        }
        complete(response, "completed");
        harness.wait(agent_wait(agent)).await;
        if stage == 2 {
            store::faults::fail_after(
                harness._directory.path(),
                store::faults::Phase::AfterPublish,
                0,
            );
        }
        assert_eq!(
            harness.receive(agent_wait(agent)).await["result"]["message"],
            "completed"
        );
        let disk = store::load(harness._directory.path(), harness.root.id())
            .await
            .unwrap()
            .unwrap();
        assert!(disk.line(&agent).execution.is_none());
        assert!(!disk.line(&agent).result.is_unread());
        assert_eq!(disk.line(&agent).result.get().unwrap().message, "completed");
        assert_eq!(
            harness.call("list", json!({})).await.unwrap()["agents"][0]["unread"],
            false
        );
        assert!(harness.send(agent, "must wait for restore").await.is_err());
        harness.control.restore(harness.root).await.unwrap();
    }
}

#[tokio::test]
async fn display_view_tracks_child_execution_and_settled_usage() {
    let mut harness = Harness::new();
    let agent = harness.agent("default").await;
    harness.send(agent, "work").await.unwrap();
    let running = harness.view();
    let child = &running.agents[0];
    assert_eq!(child.identity.id(), agent);
    assert_eq!(child.execution, ash_core::ChildExecution::Running);
    assert!(matches!(
        child.session.as_ref().unwrap().phase,
        ash_core::SessionPhase::Running { .. }
    ));
    harness
        .next()
        .await
        .1
        .send(vec![
            ModelEvent::Reasoning("private reasoning".into()),
            ModelEvent::Text("complete answer".into()),
            ModelEvent::Usage {
                input_tokens: 100,
                output_tokens: 20,
            },
            ModelEvent::Stop(StopReason::EndTurn),
        ])
        .unwrap();
    let received = harness.wait(agent_wait(agent)).await;
    assert_eq!(received.result.unwrap().message, "complete answer");
    let settled = harness.view();
    let child = &settled.agents[0];
    assert_eq!(child.execution, ash_core::ChildExecution::Idle);
    assert!(child.unread);
    let session = child.session.as_ref().unwrap();
    assert_eq!(session.phase, ash_core::SessionPhase::Idle);
    assert_eq!(session.stats.turns, 1);
    assert_eq!(session.total_activity().stats.input_tokens, 100);
    assert_eq!(session.total_activity().stats.output_tokens, 20);
    assert_eq!(running.agents[0].session.as_ref().unwrap().stats.turns, 0);
}

#[tokio::test]
async fn restored_child_snapshot_keeps_session_usage_across_turns() {
    let mut harness = Harness::new();
    let agent = harness.agent("default").await;
    for _ in 0..2 {
        harness.send(agent, "work").await.unwrap();
        harness
            .next()
            .await
            .1
            .send(vec![
                ModelEvent::Usage {
                    input_tokens: 100,
                    output_tokens: 20,
                },
                ModelEvent::Text("done".into()),
                ModelEvent::Stop(StopReason::EndTurn),
            ])
            .unwrap();
        harness.receive(agent_wait(agent)).await;
    }
    let before = harness.view();
    let mut recovered = Harness::new();
    recovered.root = harness.root;
    copy_directory(harness._directory.path(), recovered._directory.path());
    recovered.control.restore(recovered.root).await.unwrap();
    let after = recovered.view();
    for view in [&before, &after] {
        let stats = view.agents[0].session.as_ref().unwrap().stats;
        assert_eq!(stats.turns, 2);
        assert_eq!(stats.usage.input_tokens, 200);
        assert_eq!(stats.usage.output_tokens, 40);
    }
    assert!(recovered.requests.is_empty());
}

fn copy_directory(source: &std::path::Path, destination: &std::path::Path) {
    std::fs::create_dir_all(destination).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let target = destination.join(entry.file_name());
        if entry.path().is_dir() {
            copy_directory(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[tokio::test]
async fn concurrent_creation_assigns_distinct_names() {
    let harness = Harness::new();
    let outputs =
        futures::future::join_all((0..12).map(|_| harness.call("agent", json!({})))).await;
    let names = outputs
        .into_iter()
        .map(|output| output.unwrap()["agent"].as_str().unwrap().to_string())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(names.len(), 12);
}

#[tokio::test]
async fn wait_and_message_in_one_batch_do_not_bypass_durable_receipt_gate() {
    let mut harness = Harness::new();
    let agent = harness.agent("default").await;
    harness.send(agent, "child task").await.unwrap();
    complete(harness.next().await.1, "child result");
    harness.wait(agent_wait(agent)).await;
    let parent = Agent::new(ModelId::new("test"), harness.control.tools().unwrap());
    let session = harness
        .runtime
        .clone()
        .with_initializer(move |config, _| parent.clone().configure(config))
        .start_at(
            &Agent::new(ModelId::new("test"), Vec::new()).config(),
            harness.root,
        )
        .unwrap();
    let turn = session.submit("receive the child").await.unwrap();
    let (_, reply) = harness.next().await;
    reply
        .send(vec![
            ModelEvent::ToolCall {
                id: ash_core::ToolCallId::new(),
                name: "receive".into(),
                arguments: harness
                    .named(serde_json::to_value(agent_wait(agent)).unwrap())
                    .await
                    .to_string(),
            },
            ModelEvent::ToolCall {
                id: ash_core::ToolCallId::new(),
                name: "message".into(),
                arguments: harness
                    .named(json!({"agent_id":agent,"message":"too early"}))
                    .await
                    .to_string(),
            },
            ModelEvent::Stop(StopReason::EndTurn),
        ])
        .unwrap();
    let (request, reply) = harness.next().await;
    let calls = request
        .context
        .current()
        .unwrap()
        .1
        .iter()
        .flat_map(|step| step.tool_calls())
        .collect::<Vec<_>>();
    assert!(calls[0].result.is_ok());
    assert!(calls[1].result.is_err());
    complete(reply, "received");
    turn.wait().await.unwrap();
    let listing = value(
        &harness
            .control
            .list(context(harness.root), ListArgs { agent_id: None })
            .await
            .unwrap(),
    );
    assert_eq!(listing["agents"][0]["unread"], false);
    let mut recovered = Harness::new();
    recovered.root = harness.root;
    copy_directory(harness._directory.path(), recovered._directory.path());
    recovered.control.restore(recovered.root).await.unwrap();
    let listing = value(
        &recovered
            .control
            .list(context(recovered.root), ListArgs { agent_id: None })
            .await
            .unwrap(),
    );
    assert_eq!(listing["agents"][0]["unread"], false);
    assert!(recovered.requests.try_recv().is_err());
}

#[tokio::test]
async fn missing_completed_child_history_is_not_silently_recreated() {
    let mut original = Harness::new();
    let agent = original.agent("default").await;
    original.send(agent, "task").await.unwrap();
    complete(original.next().await.1, "completed");
    original.receive(agent_wait(agent)).await;
    let mut recovered = Harness::new();
    recovered.root = original.root;
    copy_directory(original._directory.path(), recovered._directory.path());
    std::fs::remove_file(recovered._directory.path().join(format!("{agent}.jsonl"))).unwrap();
    assert!(recovered
        .control
        .restore(recovered.root)
        .await
        .unwrap_err()
        .to_string()
        .contains("session record is missing"));
    assert!(recovered.requests.try_recv().is_err());
}

#[tokio::test]
async fn published_creation_sync_failure_retains_recoverable_agent_and_pauses_submission() {
    let original = Harness::new();
    original.call("list", json!({})).await.unwrap();
    store::faults::fail_after(
        original._directory.path(),
        store::faults::Phase::AfterPublish,
        0,
    );
    let error = original
        .call(
            "agent",
            json!({
                "prompt":"must not start"
            }),
        )
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("agent retained and collaboration paused"));
    let listing = original.call("list", json!({})).await.unwrap();
    assert_eq!(listing["agents"].as_array().unwrap().len(), 1);
    assert!(original.requests.is_empty());
    assert!(original.call("agent", json!({})).await.is_err());
    let name = listing["agents"][0]["agent"].as_str().unwrap();
    assert!(original
        .call("message", json!({"agent":name,"message":"blocked"}))
        .await
        .is_err());
    let mut recovered = Harness::new();
    recovered.root = original.root;
    copy_directory(original._directory.path(), recovered._directory.path());
    recovered.control.restore(recovered.root).await.unwrap();
    let restored = recovered.call("list", json!({"agent":name})).await.unwrap();
    assert_eq!(restored["agent"], name);
    recovered
        .call("message", json!({"agent":name,"message":"resume"}))
        .await
        .unwrap();
    complete(recovered.next().await.1, "recovered");
    assert_eq!(
        recovered
            .call("receive", json!({"agent":name}))
            .await
            .unwrap()["result"]["message"],
        "recovered"
    );
}

#[tokio::test]
async fn initial_submission_save_failure_returns_created_agent_and_receivable_diagnostic() {
    for (phase, diagnostic_failure) in [
        (store::faults::Phase::BeforePublish, false),
        (store::faults::Phase::BeforePublish, true),
    ] {
        let mut harness = Harness::new();
        harness.call("list", json!({})).await.unwrap();
        store::faults::fail_after(harness._directory.path(), phase, 1);
        if diagnostic_failure {
            store::faults::fail_after(harness._directory.path(), phase, 0);
        }
        let created = harness
            .call(
                "agent",
                json!({
                    "prompt":"first task"
                }),
            )
            .await
            .unwrap();
        assert_eq!(created["created"], true);
        assert_eq!(created["started"], false);
        assert_eq!(created["unread"], true);
        assert!(created["start_error"]
            .as_str()
            .unwrap()
            .contains("initial task could not start"));
        assert_eq!(
            created["start_error"]
                .as_str()
                .unwrap()
                .contains("cannot persist failure diagnostic"),
            diagnostic_failure
        );
        assert!(harness.requests.is_empty());
        let name = created["agent"].as_str().unwrap();
        let received = harness
            .call("receive", json!({"agent":name}))
            .await
            .unwrap();
        assert_eq!(received["result"]["status"], "failed");
        assert!(received["result"]["message"]
            .as_str()
            .unwrap()
            .contains("injected state save failure"));
        harness
            .call(
                "message",
                json!({"agent":name,"message":"retry same agent"}),
            )
            .await
            .unwrap();
        complete(harness.next().await.1, "done");
        assert_eq!(
            harness
                .call("receive", json!({"agent":name}))
                .await
                .unwrap()["result"]["message"],
            "done"
        );
        assert_eq!(harness.view().agents.len(), 1);
    }
}

#[tokio::test]
async fn invalid_or_unpublished_creation_leaves_no_children() {
    let harness = Harness::new();
    for args in [
        json!({"type":"group"}),
        json!({"type":"single"}),
        json!({"members":[]}),
        json!({"instructions":"shared"}),
        json!({"profile":"missing"}),
        json!({"prompt":" "}),
    ] {
        assert!(harness.call("agent", args).await.is_err());
    }
    harness.call("list", json!({})).await.unwrap();
    store::faults::fail_after(
        harness._directory.path(),
        store::faults::Phase::BeforePublish,
        0,
    );
    assert!(harness
        .call("agent", json!({"prompt":"must not run"}))
        .await
        .is_err());
    assert!(harness.call("list", json!({})).await.unwrap()["agents"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(harness.requests.is_empty());
}

#[tokio::test]
async fn children_cannot_create_or_control_peers() {
    let harness = Harness::new();
    let first = harness.agent("default").await;
    let second = harness.agent("review").await;
    let child = harness.root.child();
    let identity =
        SessionIdentity::try_from_parts(first, harness.root.id(), Some(harness.root.id())).unwrap();
    for caller in [identity, child] {
        assert!(harness
            .control
            .create(
                context(caller),
                AgentArgs {
                    profile: "default".into(),
                    prompt: None
                }
            )
            .await
            .is_err());
        assert!(harness
            .control
            .message(
                context(caller),
                MessageArgs {
                    agent_id: second,
                    message: "forbidden".into()
                }
            )
            .await
            .is_err());
        assert!(harness
            .control
            .wait(context(caller), agent_wait(second))
            .await
            .is_err());
        assert!(harness
            .control
            .list(
                context(caller),
                ListArgs {
                    agent_id: Some(second)
                }
            )
            .await
            .is_err());
        assert!(harness
            .control
            .remove(context(caller), RemoveArgs { agent_id: second })
            .await
            .is_err());
    }
}

#[tokio::test]
async fn recovery_preserves_names_and_reports_interruption_without_replay() {
    let mut original = Harness::new();
    let agent = original.agent("review").await;
    original.send(agent, "active work").await.unwrap();
    let (_, reply) = original.next().await;
    let expected = original.named(json!({"agent_id":agent})).await;
    let mut recovered = Harness::new();
    recovered.root = original.root;
    copy_directory(original._directory.path(), recovered._directory.path());
    recovered.control.restore(recovered.root).await.unwrap();
    assert!(recovered.requests.is_empty());
    assert_eq!(recovered.named(json!({"agent_id":agent})).await, expected);
    assert!(recovered.send(agent, "too early").await.is_err());
    assert_eq!(
        recovered.receive(agent_wait(agent)).await["result"]["status"],
        "interrupted"
    );
    recovered.send(agent, "continue").await.unwrap();
    let (request, response) = recovered.next().await;
    assert!(!request.tools.iter().any(
        |tool| ["agent", "message", "receive", "list", "remove"].contains(&tool.name.as_str())
    ));
    complete(response, "resumed");
    assert_eq!(
        recovered.receive(agent_wait(agent)).await["result"]["message"],
        "resumed"
    );
    original.control.close(original.root.id()).await.unwrap();
    drop(reply);
}

#[tokio::test]
async fn restore_rejects_unknown_state_without_overwriting_it() {
    let original = Harness::new();
    let agent = original.agent("default").await;
    original.control.close(original.root.id()).await.unwrap();
    let path = original
        ._directory
        .path()
        .join("collab")
        .join(original.root.id().to_string())
        .join("state.json");
    let mut record = value(&std::fs::read_to_string(&path).unwrap());
    record["nodes"][agent.to_string()]["unknown_field"] = json!(true);
    let data = record.to_string();
    std::fs::write(&path, &data).unwrap();
    assert!(original.control.restore(original.root).await.is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), data);
    assert!(original.requests.is_empty());
}

#[tokio::test]
async fn nested_persisted_children_are_rejected() {
    let original = Harness::new();
    let first = original.agent("default").await;
    let second = original.agent("review").await;
    let path = original
        ._directory
        .path()
        .join("collab")
        .join(original.root.id().to_string())
        .join("state.json");
    let mut saved = value(&std::fs::read_to_string(&path).unwrap());
    saved["nodes"][second.to_string()]["identity"] = serde_json::to_value(
        SessionIdentity::try_from_parts(second, original.root.id(), Some(first)).unwrap(),
    )
    .unwrap();
    std::fs::write(&path, saved.to_string()).unwrap();
    let mut recovered = Harness::new();
    recovered.root = original.root;
    copy_directory(original._directory.path(), recovered._directory.path());
    assert!(recovered
        .control
        .restore(recovered.root)
        .await
        .unwrap_err()
        .to_string()
        .contains("invalid persisted child identity"));
    assert!(recovered.requests.is_empty());
}

#[tokio::test]
async fn concurrent_receives_commit_together_and_cancellation_keeps_successful_receipts() {
    for cancel in [false, true] {
        let mut harness = Harness::new();
        let first = harness.agent("default").await;
        let second = harness.agent("review").await;
        harness.send(first, "first").await.unwrap();
        let (_, first_reply) = harness.next().await;
        harness.send(second, "second").await.unwrap();
        let (_, second_reply) = harness.next().await;
        let parent = harness
            .control
            .install_root(Agent::new(ModelId::new("test"), Vec::new()))
            .unwrap();
        let session = harness
            .runtime
            .clone()
            .with_initializer(move |config, _| parent.clone().configure(config))
            .start_at(
                &Agent::new(ModelId::new("test"), Vec::new()).config(),
                harness.root,
            )
            .unwrap();
        let turn = session.submit("collect both").await.unwrap();
        let (_, reply) = harness.next().await;
        let mut calls = Vec::new();
        for id in [first, second] {
            calls.push(ModelEvent::ToolCall {
                id: ash_core::ToolCallId::new(),
                name: "receive".into(),
                arguments: harness.named(json!({"agent_id":id})).await.to_string(),
            });
        }
        calls.push(ModelEvent::Stop(StopReason::EndTurn));
        reply.send(calls).unwrap();
        complete(first_reply, "first result");
        harness.wait(agent_wait(first)).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(25), harness.requests.recv())
                .await
                .is_err()
        );
        assert!(harness.send(first, "too early").await.is_err());
        if cancel {
            turn.cancellation_token().cancel();
            turn.wait().await.unwrap();
            assert!(harness.requests.is_empty());
        } else {
            complete(second_reply, "second result");
            let (request, reply) = harness.next().await;
            let calls = request
                .context
                .current()
                .unwrap()
                .1
                .iter()
                .flat_map(|step| step.tool_calls())
                .collect::<Vec<_>>();
            assert_eq!(calls.len(), 2);
            assert!(calls.iter().all(|call| call.result.is_ok()));
            complete(reply, "collected");
            turn.wait().await.unwrap();
        }
        let listing = value(
            &harness
                .control
                .list(
                    context(harness.root),
                    ListArgs {
                        agent_id: Some(first),
                    },
                )
                .await
                .unwrap(),
        );
        assert_eq!(listing["unread"], false);
        let record = std::fs::read_to_string(
            harness
                ._directory
                .path()
                .join(format!("{}.jsonl", harness.root.id())),
        )
        .unwrap();
        assert!(record
            .lines()
            .map(value)
            .any(|record| record["type"] == "turn_step"
                && record.to_string().contains("first result")));
        harness.control.close(harness.root.id()).await.unwrap();
        if cancel {
            assert_eq!(
                harness.receive(agent_wait(second)).await["result"]["status"],
                "cancelled"
            );
        }
    }
}

#[tokio::test]
async fn unpublished_child_releases_its_lock_before_the_record_is_removed() {
    let harness = Harness::new();
    harness.call("list", json!({})).await.unwrap();
    store::faults::fail_after(
        harness._directory.path(),
        store::faults::Phase::BeforePublish,
        0,
    );
    assert!(harness
        .call("agent", json!({"prompt": "must not publish"}))
        .await
        .is_err());
    assert_eq!(
        harness
            .control
            .delete_session_tree(harness.root.id())
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn closing_releases_child_locks_and_allows_restore() {
    let harness = Harness::new();
    let child = harness.agent("default").await;
    let identity =
        SessionIdentity::try_from_parts(child, harness.root.id(), Some(harness.root.id())).unwrap();
    harness.control.close(harness.root.id()).await.unwrap();
    let opened = harness
        .runtime
        .restore_child(identity)
        .await
        .unwrap()
        .unwrap();
    opened.close().await.unwrap();
    harness.control.restore(harness.root).await.unwrap();
    assert_eq!(
        harness.call("list", json!({})).await.unwrap()["agents"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn busy_child_keeps_tree_and_records_until_close_can_retry() {
    let mut harness = Harness::new();
    let child = harness.agent("default").await;
    let session = harness.control.child_session(harness.root, child).unwrap();
    let turn = session.submit(ash_core::Input::user("busy")).await.unwrap();
    let (_, reply) = harness.next().await;

    assert!(harness.control.close(harness.root.id()).await.is_err());
    assert!(harness
        .control
        .delete_session_tree(harness.root.id())
        .await
        .is_err());
    assert!(store::directory(harness._directory.path(), harness.root.id()).exists());
    assert!(harness
        ._directory
        .path()
        .join(format!("{child}.jsonl"))
        .exists());

    complete(reply, "done");
    turn.wait().await.unwrap();
    assert_eq!(
        harness
            .control
            .delete_session_tree(harness.root.id())
            .await
            .unwrap(),
        1
    );
    assert!(!store::directory(harness._directory.path(), harness.root.id()).exists());
}

#[tokio::test]
async fn deletes_tree_when_a_child_actor_has_already_closed() {
    let harness = Harness::new();
    let child = harness.agent("default").await;
    harness
        .control
        .child_session(harness.root, child)
        .unwrap()
        .close()
        .await
        .unwrap();

    assert_eq!(
        harness
            .control
            .delete_session_tree(harness.root.id())
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn restores_closed_children_after_partial_close_failure() {
    let mut harness = Harness::new();
    let closed_child = harness.agent("default").await;
    let busy_child = harness.agent("default").await;
    let closed_session = harness
        .control
        .child_session(harness.root, closed_child)
        .unwrap();
    let busy_session = harness
        .control
        .child_session(harness.root, busy_child)
        .unwrap();
    let turn = busy_session
        .submit(ash_core::Input::user("busy"))
        .await
        .unwrap();
    let (_, reply) = harness.next().await;

    assert!(harness.control.close(harness.root.id()).await.is_err());
    assert!(closed_session.is_closed());
    complete(reply, "done");
    turn.wait().await.unwrap();
    store::faults::fail_after(
        harness._directory.path(),
        store::faults::Phase::BeforePublish,
        0,
    );
    assert!(harness.control.restore(harness.root).await.is_err());
    let view = harness.view();
    assert_eq!(
        view.lifecycle,
        ash_core::CollaborationLifecycle::Unavailable
    );
    assert_eq!(
        view.agents
            .iter()
            .find(|agent| agent.identity.id() == closed_child)
            .unwrap()
            .session
            .as_ref()
            .unwrap()
            .phase,
        ash_core::SessionPhase::Idle
    );
    harness.control.restore(harness.root).await.unwrap();

    harness.send(closed_child, "restored").await.unwrap();
    let (_, reply) = harness.next().await;
    complete(reply, "available again");
    harness
        .wait(WaitArgs {
            agent_id: closed_child,
        })
        .await;
    harness.control.close(harness.root.id()).await.unwrap();
}

#[tokio::test]
async fn deleting_tree_removes_children_and_coordination_without_root_history() {
    let harness = Harness::new();
    let child = harness.agent("default").await;
    assert_eq!(
        harness
            .control
            .delete_session_tree(harness.root.id())
            .await
            .unwrap(),
        1
    );
    assert!(!harness
        ._directory
        .path()
        .join(format!("{child}.jsonl"))
        .exists());
    assert!(!store::directory(harness._directory.path(), harness.root.id()).exists());
    assert_eq!(
        harness
            .control
            .delete_session_tree(harness.root.id())
            .await
            .unwrap(),
        0
    );
}
