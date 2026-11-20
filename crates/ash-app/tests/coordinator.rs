//! Public regression for in-process coordination: unordered completion, context reuse,
//! partial failure, interruption, parent Stop and the root/direct-child topology.
use ash_app::{
    AgentState, AgentTask, App, AppConfig, CreateAgent, Harness, Models, OperationId, WaitAgents,
    WaitReason,
};
use ash_core::{
    define_tool, AppError, AshError, CancellationToken, Item, ItemBody, ItemId, ModelClient,
    ModelEvent, ModelRequest, ModelStream, ProjectId, ProtocolError, SessionId, StopReason, Tool,
    ToolCallId, ToolError, ToolOutput, ToolProgress, Turn, TurnResult,
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::Notify;

const MAX_ROUNDS: u8 = 2;

#[derive(Default)]
struct Gate {
    hold: AtomicBool,
    started: Notify,
    release: Notify,
}

impl Gate {
    fn hold(&self) {
        self.hold.store(true, Ordering::SeqCst);
    }

    fn unhold(&self) {
        self.hold.store(false, Ordering::SeqCst);
    }
}

struct FixtureModel {
    a: Arc<Gate>,
    hold_started: Notify,
}

impl FixtureModel {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            a: Arc::new(Gate::default()),
            hold_started: Notify::new(),
        })
    }
}

impl ModelClient for FixtureModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let current = request.context.current();
        let input = current.map_or_else(String::new, |(input, _)| input.text());
        let has_result = current.is_some_and(|(_, items)| {
            items
                .iter()
                .any(|item| matches!(item.as_ref(), ash_core::ModelItem::ToolCall(_)))
        });
        if has_result {
            return Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text("evidence confirmed".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])));
        }
        if input.contains("hold") {
            self.hold_started.notify_one();
            return Ok(Box::pin(futures::stream::pending()));
        }
        let (topic, round) = if input.contains("Reuse") {
            ("A", 2)
        } else if input.contains("topic A") {
            ("A", 1)
        } else if input.contains("topic B") {
            ("B", 1)
        } else {
            return Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text("no delegated work".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])));
        };
        let arguments = serde_json::json!({"topic": topic, "round": round}).to_string();
        let gate = Arc::clone(&self.a);
        let hold = topic == "A";
        Ok(Box::pin(
            futures::stream::once(async move {
                gate.started.notify_one();
                if hold && gate.hold.load(Ordering::SeqCst) {
                    gate.release.notified().await;
                }
                Ok(ModelEvent::ToolCall {
                    id: ToolCallId::new(),
                    name: "coordinator_finding".into(),
                    arguments,
                })
            })
            .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                StopReason::EndTurn,
            ))])),
        ))
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
struct FindingRequest {
    topic: String,
    round: u8,
}

#[derive(Debug, Deserialize, Serialize)]
struct Finding {
    topic: String,
    round: u8,
    verdict: String,
}

fn finding_tool(fail_b: bool) -> Arc<dyn Tool> {
    define_tool(
        "coordinator_finding",
        "Return one confirmed coordination finding as typed JSON",
        move |_, request: FindingRequest| async move {
            if fail_b && request.topic == "B" {
                return Err(ToolError::Execution("fixture topic B failed".into()));
            }
            let verdict = format!(
                "round {} confirmed {} boundary evidence",
                request.round, request.topic
            );
            let finding = Finding {
                topic: request.topic,
                round: request.round,
                verdict,
            };
            let text = serde_json::to_string(&finding)
                .map_err(|error| ToolError::Execution(error.to_string()))?;
            Ok::<_, ToolError>(ToolOutput::from(text))
        },
    )
    .unwrap()
}

fn findings(history: &[(Turn, Vec<Item>)]) -> Vec<Finding> {
    history
        .iter()
        .flat_map(|(_, items)| items)
        .filter_map(|part| {
            let ItemBody::Tool {
                name,
                progress:
                    ToolProgress::Finished {
                        result: Ok(output), ..
                    },
                ..
            } = &part.body
            else {
                return None;
            };
            (name == "coordinator_finding")
                .then(|| serde_json::from_str(&output.text).ok())
                .flatten()
        })
        .collect()
}

fn tool_failure(history: &[(Turn, Vec<Item>)]) -> Option<String> {
    history
        .iter()
        .flat_map(|(_, items)| items)
        .find_map(|part| match &part.body {
            ItemBody::Tool {
                name,
                progress:
                    ToolProgress::Finished {
                        result: Err(error), ..
                    },
                ..
            } if name == "coordinator_finding" => Some(error.clone()),
            _ => None,
        })
}

fn create(name: &str, input: &str) -> CreateAgent {
    CreateAgent {
        name: name.into(),
        input: input.into(),
        profile: None,
        request_id: None,
    }
}

fn task(input: &str) -> AgentTask {
    AgentTask {
        input: input.into(),
        request_id: None,
    }
}

fn wait(agent_ids: &[SessionId]) -> WaitAgents {
    WaitAgents {
        agent_ids: Some(agent_ids.to_vec()),
        timeout: Some(30),
    }
}

struct Fixture {
    app: Arc<App>,
    model: Arc<FixtureModel>,
    owner: SessionId,
    source: ItemId,
    product: ProjectId,
    shared: ProjectId,
    _directory: tempfile::TempDir,
}

async fn open_fixture(fail_b: bool) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let shared_path = directory.path().join("shared");
    std::fs::create_dir(&shared_path).unwrap();
    let model = FixtureModel::new();
    let models = Models::from_config(
        serde_json::from_value(serde_json::json!({
            "providers": {"fixture": {"models": {
                "model": {"protocol": "openai", "context_window": 200000}
            }}}
        }))
        .unwrap(),
    )
    .unwrap()
    .with_client("fixture/model", model.clone())
    .unwrap();
    let app = Arc::new(
        App::open_with_harness(
            config(&directory.path().join("data")),
            Arc::new(models),
            Harness::custom(vec![finding_tool(fail_b)], Vec::new()),
        )
        .await
        .unwrap(),
    );
    let product = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let shared = app.create_project(shared_path, None).await.unwrap();
    let owner = SessionId::new();
    app.create_session(owner, product.id, None, None)
        .await
        .unwrap();
    let source = ItemId::new();
    let branch = app.session(owner).await.unwrap().session.selected_branch_id;
    app.inject(branch, source, "coordinate fixture work".into(), None)
        .await
        .unwrap();
    Fixture {
        app,
        model,
        owner,
        source,
        product: product.id,
        shared: shared.id,
        _directory: directory,
    }
}

fn config(data: &Path) -> AppConfig {
    AppConfig {
        data_dir: data.into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn parallel_children_finish_out_of_order_and_followup_reuses_context() {
    let fixture = open_fixture(false).await;
    let host = fixture
        .app
        .collaboration(fixture.owner, fixture.source)
        .await
        .unwrap();
    fixture.model.a.hold();
    let (left, right) = tokio::try_join!(
        host.create(OperationId::new(), create("evidence-a", "topic A")),
        host.create_in_workspace(
            OperationId::new(),
            create("evidence-b", "topic B"),
            fixture.shared,
        ),
    )
    .unwrap();
    assert_eq!(
        fixture.app.workspace(left.agent_id).await.unwrap().id,
        fixture.product
    );
    assert_eq!(
        fixture.app.workspace(right.agent_id).await.unwrap().id,
        fixture.shared
    );
    assert_eq!(
        fixture
            .app
            .session(right.agent_id)
            .await
            .unwrap()
            .session
            .project_id,
        fixture.product
    );

    let app = fixture.app.clone();
    let owner = fixture.owner;
    let drain = tokio::spawn(async move { app.drain(owner).await });
    tokio::time::timeout(Duration::from_secs(10), fixture.model.a.started.notified())
        .await
        .unwrap();
    let ready = host
        .wait(wait(&[right.agent_id]), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(ready.reason, WaitReason::TargetReady);
    assert!(matches!(
        ready.agents.as_slice(),
        [target] if target.agent_id == right.agent_id && target.state == AgentState::Idle
    ));
    assert!(
        fixture
            .app
            .session(left.agent_id)
            .await
            .unwrap()
            .active_turn_id
            .is_some(),
        "left child should still be blocked while right finishes"
    );
    fixture.model.a.unhold();
    fixture.model.a.release.notify_one();
    drain.await.unwrap().unwrap();

    for agent in [left.agent_id, right.agent_id] {
        assert_eq!(
            fixture.app.session(agent).await.unwrap().last_result,
            Some(TurnResult::Stopped(StopReason::EndTurn))
        );
    }
    let left_round_one = findings(&fixture.app.export_history(left.agent_id).await.unwrap());
    let right_round_one = findings(&fixture.app.export_history(right.agent_id).await.unwrap());
    assert_eq!(left_round_one.len(), 1);
    assert_eq!(
        (left_round_one[0].topic.as_str(), left_round_one[0].round),
        ("A", 1)
    );
    assert_eq!(right_round_one.len(), 1);
    assert_eq!(
        (right_round_one[0].topic.as_str(), right_round_one[0].round),
        ("B", 1)
    );

    let operation = OperationId::new();
    let reuse = task("Reuse topic A evidence for the next step");
    let receipt = host
        .followup(operation, left.agent_id, reuse.clone())
        .await
        .unwrap();
    assert_eq!(
        host.followup(operation, left.agent_id, reuse)
            .await
            .unwrap(),
        receipt
    );
    fixture.app.drain(owner).await.unwrap();
    let left_history = fixture.app.export_history(left.agent_id).await.unwrap();
    let left_rounds = findings(&left_history);
    assert_eq!(left_rounds.len(), 2);
    assert!(left_rounds
        .iter()
        .any(|finding| finding.topic == "A" && finding.round == 2));
    assert!(left_rounds
        .iter()
        .all(|finding| finding.round <= MAX_ROUNDS));
    assert_eq!(host.list().await.unwrap().len(), 3);

    let child_host = fixture
        .app
        .collaboration(left.agent_id, left.input_item_id)
        .await
        .unwrap();
    assert!(matches!(
        child_host
            .create(OperationId::new(), create("grandchild", "topic A"))
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn partial_failure_keeps_the_successful_sibling_result() {
    let fixture = open_fixture(true).await;
    let host = fixture
        .app
        .collaboration(fixture.owner, fixture.source)
        .await
        .unwrap();
    let (left, right) = tokio::try_join!(
        host.create(OperationId::new(), create("evidence-a", "topic A")),
        host.create(OperationId::new(), create("evidence-b", "topic B")),
    )
    .unwrap();
    fixture.app.drain(fixture.owner).await.unwrap();

    for agent in [left.agent_id, right.agent_id] {
        assert_eq!(
            fixture.app.session(agent).await.unwrap().last_result,
            Some(TurnResult::Stopped(StopReason::EndTurn))
        );
    }
    let left_findings = findings(&fixture.app.export_history(left.agent_id).await.unwrap());
    assert_eq!(left_findings.len(), 1);
    assert_eq!(left_findings[0].topic, "A");
    let right_history = fixture.app.export_history(right.agent_id).await.unwrap();
    assert!(findings(&right_history).is_empty());
    assert!(tool_failure(&right_history)
        .unwrap()
        .contains("fixture topic B failed"));

    let ready = host
        .wait(
            wait(&[left.agent_id, right.agent_id]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(ready.reason, WaitReason::TargetReady);
    assert!(ready
        .agents
        .iter()
        .all(|target| target.state == AgentState::Idle));
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn interrupt_and_parent_stop_bound_children_and_new_operations() {
    let fixture = open_fixture(false).await;
    let host = fixture
        .app
        .collaboration(fixture.owner, fixture.source)
        .await
        .unwrap();
    let held = host
        .create(OperationId::new(), create("held", "hold"))
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(10),
        fixture.model.hold_started.notified(),
    )
    .await
    .unwrap();
    host.interrupt(OperationId::new(), held.agent_id)
        .await
        .unwrap();
    fixture.app.drain(fixture.owner).await.unwrap();
    assert_eq!(
        fixture
            .app
            .session(held.agent_id)
            .await
            .unwrap()
            .last_result,
        Some(TurnResult::Cancelled)
    );
    assert!(fixture
        .app
        .session(held.agent_id)
        .await
        .unwrap()
        .active_turn_id
        .is_none());

    let child_host = fixture
        .app
        .collaboration(held.agent_id, held.input_item_id)
        .await
        .unwrap();
    assert!(matches!(
        child_host
            .create(OperationId::new(), create("grandchild", "hold"))
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));

    let stopped = host
        .create(OperationId::new(), create("held-after-cancel", "hold"))
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(10),
        fixture.model.hold_started.notified(),
    )
    .await
    .unwrap();
    fixture.app.stop(fixture.owner).await.unwrap();
    fixture.app.drain(fixture.owner).await.unwrap();
    assert_eq!(
        fixture
            .app
            .session(stopped.agent_id)
            .await
            .unwrap()
            .last_result,
        Some(TurnResult::Cancelled)
    );
    assert!(matches!(
        host.create(OperationId::new(), create("after-stop", "topic A"))
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    assert!(matches!(
        host.followup(
            OperationId::new(),
            stopped.agent_id,
            task("Reuse topic A evidence after stop")
        )
        .await,
        Err(AshError::App(AppError::Busy))
    ));
    fixture.app.shutdown().await.unwrap();
}
