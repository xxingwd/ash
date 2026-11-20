//! Explicit, bounded Goal continuation with a deterministic local model.
use ash_app::{
    App, AppConfig, GoalAction, GoalContinuationStatus, GoalDisarmReason, GoalPolicy, GoalRecord,
    Models,
};
use ash_core::{
    ItemBody, MessageSource, ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError,
    SessionId, StopReason, ToolCallId,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[derive(Default)]
struct Fixture(AtomicUsize);
impl ModelClient for Fixture {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let call = self.0.fetch_add(1, Ordering::SeqCst);
        let event = if call.is_multiple_of(2) {
            let record = request
                .context
                .effective_context()
                .iter()
                .find_map(|record| match &record.update {
                    ash_core::ContextUpdate::Section {
                        source,
                        key,
                        text: Some(text),
                    } if source == "goal" && key == "current" => text
                        .split_once('\n')
                        .and_then(|(_, json)| serde_json::from_str::<GoalRecord>(json).ok()),
                    _ => None,
                })
                .ok_or_else(|| ProtocolError::InvalidRequest("missing structured Goal".into()))?;
            ModelEvent::ToolCall {
                id: ToolCallId::new(), name: "update_goal".into(),
                arguments: serde_json::json!({"expected_revision":record.revision,"action":{"kind":"progress","progress":format!("Fixture round {} recorded",call / 2 + 1)}}).to_string(),
            }
        } else {
            ModelEvent::Text("Round finished; no external side effects were requested.".into())
        };
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let model = Arc::new(Fixture::default());
    let models = Models::from_config(serde_json::from_value(serde_json::json!({
        "providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}
    }))?)?
    .with_client("fixture/model", model.clone())?;
    let app = App::open(
        AppConfig {
            data_dir: directory.path().join("data"),
            ..Default::default()
        },
        Arc::new(models),
    )
    .await?;
    let project = app.create_project(directory.path().into(), None).await?;
    let root = SessionId::new();
    app.create_session(root, project.id, None, None).await?;
    let goal = app
        .update_goal(
            root,
            0,
            GoalAction::Create {
                content: "Record two bounded fixture rounds".into(),
            },
        )
        .await?;
    let active = app
        .update_goal(root, goal.revision, GoalAction::Activate {})
        .await?;
    anyhow::ensure!(
        model.0.load(Ordering::SeqCst) == 0,
        "Active must not start work"
    );
    app.arm_goal(
        root,
        active.revision,
        GoalPolicy {
            max_rounds: 2,
            max_stalled_rounds: 2,
            max_seconds: 30,
        },
    )
    .await?;
    tokio::time::timeout(std::time::Duration::from_secs(10), app.drain(root)).await??;
    let continuation = app
        .goal_continuation(root)
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing continuation report"))?;
    anyhow::ensure!(
        continuation.status
            == GoalContinuationStatus::Disarmed {
                reason: GoalDisarmReason::RoundLimit
            },
        "finite budget must stop continuation"
    );
    anyhow::ensure!(
        continuation.rounds_started == 2 && continuation.in_flight.is_none(),
        "exactly two rounds must finish"
    );
    let history = app.export_history(root).await?;
    anyhow::ensure!(
        history
            .iter()
            .flat_map(|(_, items)| items)
            .filter(|item| matches!(
                &item.body,
                ItemBody::Message {
                    source: MessageSource::Goal { .. },
                    ..
                }
            ))
            .count()
            == 2,
        "automatic inputs must retain truthful provenance"
    );
    anyhow::ensure!(
        model.0.load(Ordering::SeqCst) == 4,
        "two rounds each use a tool request and final answer, not two provider attempts total"
    );
    println!("{}", serde_json::to_string_pretty(&continuation)?);
    app.shutdown().await?;
    Ok(())
}
