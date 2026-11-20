//! Run with `cargo run -p ash-app --example coordinator` (temporary SQLite, no network).
//! A trusted in-process host decomposes work, runs direct children in parallel, reads their
//! confirmed typed tool results, reuses one child context, and prints a machine-readable plan.
use ash_app::{AgentTask, App, AppConfig, CreateAgent, Harness, Models, OperationId, WaitAgents};
use ash_core::{
    define_tool, CancellationToken, Item, ItemBody, ItemId, ModelClient, ModelEvent, ModelRequest,
    ModelStream, ProtocolError, SessionId, StopReason, Tool, ToolCallId, ToolError, ToolOutput,
    ToolProgress, Turn, TurnResult,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const MAX_TASKS: usize = 2;
const MAX_ROUNDS: u8 = 2;
const WAIT_TIMEOUT_SECONDS: u64 = 30;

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

#[derive(Serialize)]
struct ConfirmedFinding {
    agent_id: SessionId,
    finding: Finding,
}

#[derive(Serialize)]
struct CoordinatorReport {
    rounds: u8,
    confirmed: Vec<ConfirmedFinding>,
    cancelled_probe: SessionId,
    next: &'static str,
}

#[derive(Default)]
struct ScenarioModel {
    hold_started: tokio::sync::Notify,
}

impl ModelClient for ScenarioModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let current = request.context.current();
        let input = current.map_or_else(String::new, |(input, _)| input.text());
        let has_result = current.is_some_and(|(_, items)| {
            items
                .iter()
                .any(|item| matches!(item.as_ref(), ash_core::ModelItem::ToolCall(call) if call.result.is_ok()))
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
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: "coordinator_finding".into(),
                arguments,
            }),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

fn finding_tool() -> anyhow::Result<Arc<dyn Tool>> {
    Ok(define_tool(
        "coordinator_finding",
        "Return one confirmed coordination finding as typed JSON",
        |_, request: FindingRequest| async move {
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
    )?)
}

fn confirmed_findings(history: &[(Turn, Vec<Item>)]) -> Vec<Finding> {
    history
        .iter()
        .flat_map(|(_, items)| items)
        .filter_map(|item| {
            let ItemBody::Tool {
                name,
                progress:
                    ToolProgress::Finished {
                        result: Ok(output), ..
                    },
                ..
            } = &item.body
            else {
                return None;
            };
            (name == "coordinator_finding")
                .then(|| serde_json::from_str(&output.text).ok())
                .flatten()
        })
        .collect()
}

fn request(name: &str, input: &str) -> CreateAgent {
    CreateAgent {
        name: name.into(),
        input: input.into(),
        profile: None,
        request_id: None,
    }
}

fn ensure_stopped(result: Option<TurnResult>, agent: SessionId) -> anyhow::Result<()> {
    anyhow::ensure!(
        result == Some(TurnResult::Stopped(StopReason::EndTurn)),
        "agent {agent} did not stop normally: {result:?}"
    );
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let shared_directory = directory.path().join("shared");
    std::fs::create_dir(&shared_directory)?;
    let model = Arc::new(ScenarioModel::default());
    let models = Models::from_config(serde_json::from_value(serde_json::json!({
        "providers": {"fixture": {"models": {
            "model": {"protocol": "openai", "context_window": 200000}
        }}}
    }))?)?
    .with_client("fixture/model", model.clone())?;
    let app = App::open_with_harness(
        AppConfig {
            data_dir: directory.path().join("data"),
            ..Default::default()
        },
        Arc::new(models),
        Harness::custom(vec![finding_tool()?], Vec::new()),
    )
    .await?;
    let product = app
        .create_project(directory.path().into(), Some("coordinator".into()))
        .await?;
    let shared = app
        .create_project(shared_directory, Some("shared".into()))
        .await?;
    let owner = SessionId::new();
    app.create_session(owner, product.id, None, None).await?;
    let source = ItemId::new();
    let branch = app.session(owner).await?.session.selected_branch_id;
    app.inject(
        branch,
        source,
        "Coordinate two independent evidence tasks".into(),
        None,
    )
    .await?;
    let host = app.collaboration(owner, source).await?;

    let plan = [
        (
            "evidence-a",
            "Round 1 / topic A: inspect the request boundary",
        ),
        (
            "evidence-b",
            "Round 1 / topic B: inspect the response boundary",
        ),
    ];
    anyhow::ensure!(plan.len() <= MAX_TASKS, "plan exceeds MAX_TASKS");
    let (left, right) = tokio::try_join!(
        host.create(OperationId::new(), request(plan[0].0, plan[0].1)),
        host.create_in_workspace(OperationId::new(), request(plan[1].0, plan[1].1), shared.id,),
    )?;
    anyhow::ensure!(
        app.workspace(left.agent_id).await?.id == product.id,
        "left child must use the product workspace"
    );
    anyhow::ensure!(
        app.workspace(right.agent_id).await?.id == shared.id,
        "right child must use the explicit shared workspace"
    );

    let readiness = host
        .wait(
            WaitAgents {
                agent_ids: Some(vec![left.agent_id, right.agent_id]),
                timeout: Some(WAIT_TIMEOUT_SECONDS),
            },
            CancellationToken::new(),
        )
        .await?;
    println!("first readiness: {:?}", readiness.reason);
    app.drain(owner).await?;
    ensure_stopped(app.session(left.agent_id).await?.last_result, left.agent_id)?;
    ensure_stopped(
        app.session(right.agent_id).await?.last_result,
        right.agent_id,
    )?;

    let mut confirmed = Vec::new();
    for (agent_id, topic) in [(left.agent_id, "A"), (right.agent_id, "B")] {
        let findings = confirmed_findings(&app.export_history(agent_id).await?);
        anyhow::ensure!(
            findings
                .iter()
                .any(|finding| finding.topic == topic && finding.round == 1),
            "agent {agent_id} did not confirm round 1 topic {topic}"
        );
        confirmed.extend(
            findings
                .into_iter()
                .map(|finding| ConfirmedFinding { agent_id, finding }),
        );
    }

    anyhow::ensure!(MAX_ROUNDS >= 2, "followup reuse requires two rounds");
    let reuse = host
        .followup(
            OperationId::new(),
            left.agent_id,
            AgentTask {
                input: "Reuse topic A evidence for the next step".into(),
                request_id: None,
            },
        )
        .await?;
    anyhow::ensure!(
        reuse.agent_id == left.agent_id,
        "followup moved to another child"
    );
    let held = host
        .followup(
            OperationId::new(),
            right.agent_id,
            AgentTask {
                input: "hold".into(),
                request_id: None,
            },
        )
        .await?;
    anyhow::ensure!(held.agent_id == right.agent_id, "cancel probe moved");
    model.hold_started.notified().await;
    host.interrupt(OperationId::new(), right.agent_id).await?;
    app.drain(owner).await?;

    ensure_stopped(app.session(left.agent_id).await?.last_result, left.agent_id)?;
    anyhow::ensure!(
        app.session(right.agent_id).await?.last_result == Some(TurnResult::Cancelled),
        "cancel probe did not end cancelled"
    );
    anyhow::ensure!(
        app.session(right.agent_id).await?.active_turn_id.is_none(),
        "cancel probe is still active"
    );
    let reused = confirmed_findings(&app.export_history(left.agent_id).await?)
        .into_iter()
        .filter(|finding| finding.round == 2)
        .collect::<Vec<_>>();
    anyhow::ensure!(
        reused
            .iter()
            .any(|finding| finding.topic == "A" && finding.round == 2),
        "followup did not reuse the left child context"
    );
    confirmed.extend(reused.into_iter().map(|finding| ConfirmedFinding {
        agent_id: left.agent_id,
        finding,
    }));
    let rounds = 2_u8;
    anyhow::ensure!(rounds <= MAX_ROUNDS, "coordination exceeded MAX_ROUNDS");
    anyhow::ensure!(
        confirmed
            .iter()
            .all(|confirmed| confirmed.finding.round <= MAX_ROUNDS),
        "a finding exceeded MAX_ROUNDS"
    );
    let listed = host.list().await?;
    anyhow::ensure!(
        listed.len() == 1 + plan.len(),
        "coordination tree contains unexpected agents"
    );

    let report = CoordinatorReport {
        rounds,
        confirmed,
        cancelled_probe: right.agent_id,
        next: "integrate the confirmed request and response boundaries",
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    app.shutdown().await?;
    Ok(())
}
