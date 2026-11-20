//! Diagnostics observe the existing Runtime; they do not drive it.
use ash_app::{App, AppConfig, Harness, Models};
use ash_core::{
    define_tool, Item, ItemId, ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError,
    SessionId, StopReason, ToolCallId, ToolError, ToolOutput, Turn, TurnState,
};
use std::{
    io::Write,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

const PRIVATE: &str = "diagnostic-private-content-sentinel";

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);
impl Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Logs {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

struct Model(AtomicUsize);
impl ModelClient for Model {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let events = match self.0.fetch_add(1, Ordering::SeqCst) {
            0 => {
                return Err(ProtocolError::RateLimited {
                    message: PRIVATE.into(),
                })
            }
            1 => vec![
                Ok(ModelEvent::ToolCall {
                    id: ToolCallId::new(),
                    name: "diagnostic_fixture".into(),
                    arguments: serde_json::json!({"value": PRIVATE, "reject": false}).to_string(),
                }),
                Ok(ModelEvent::ToolCall {
                    id: ToolCallId::new(),
                    name: "diagnostic_fixture".into(),
                    arguments: serde_json::json!({"value": PRIVATE, "reject": true}).to_string(),
                }),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ],
            2 => vec![
                Ok(ModelEvent::Text(PRIVATE.into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ],
            _ => {
                return Err(ProtocolError::Auth {
                    message: PRIVATE.into(),
                })
            }
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct Arguments {
    value: String,
    reject: bool,
}

async fn finished(app: &App, session: SessionId, count: usize) -> Vec<(Turn, Vec<Item>)> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let history = app.export_history(session).await.unwrap();
            if history.len() == count
                && history
                    .iter()
                    .all(|(turn, _)| matches!(turn.state, TurnState::Finished { .. }))
            {
                return history;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn runtime_diagnostics_correlate_durable_phases_without_payloads_or_replay() {
    // This integration-test binary owns its subscriber, including spawned Runtime tasks.
    let logs = Logs::default();
    let writer = logs.clone();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish(),
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model(AtomicUsize::new(0)));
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
    let tool = define_tool(
        "diagnostic_fixture",
        "Return fixture data",
        |_, arguments: Arguments| async move {
            let mut output = ToolOutput::from(arguments.value);
            if arguments.reject {
                output.effects.push(ash_core::ToolEffect::SkillLoaded {
                    name: "fixture".into(),
                    tools: vec![PRIVATE.into()],
                });
            }
            Ok::<_, ToolError>(output)
        },
    )
    .unwrap();
    let app = App::open_with_harness(
        AppConfig {
            data_dir: directory.path().join("data"),
            ..Default::default()
        },
        Arc::new(models),
        Harness::custom(vec![tool], Vec::new()),
    )
    .await
    .unwrap();
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let session = SessionId::new();
    app.create_session(session, project.id, None, None)
        .await
        .unwrap();
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let injected = ItemId::new();
    app.inject(branch, injected, PRIVATE.into(), None)
        .await
        .unwrap();
    let pending_turn = app.item(injected).await.unwrap().turn_id;
    let input = ItemId::new();
    app.followup(branch, input, PRIVATE.into(), None)
        .await
        .unwrap();
    let history = finished(&app, session, 1).await;
    let turn = history[0].0.id;
    let rejected_tool = history[0]
        .1
        .iter()
        .find(|item| {
            matches!(
                &item.body,
                ash_core::ItemBody::Tool {
                    progress: ash_core::ToolProgress::Finished { result: Err(_), .. },
                    ..
                }
            )
        })
        .expect("invalid tool effects must fail validation")
        .id;
    assert_ne!(pending_turn, turn);
    assert_eq!(app.item(injected).await.unwrap().turn_id, turn);
    assert!(matches!(
        app.turn(pending_turn).await,
        Err(ash_core::AshError::App(ash_core::AppError::NotFound))
    ));
    assert!(matches!(
        history[0].0.state,
        TurnState::Finished {
            result: ash_core::TurnResult::Stopped(_),
            ..
        }
    ));
    app.followup(branch, input, PRIVATE.into(), None)
        .await
        .unwrap();
    assert_eq!(
        model.0.load(Ordering::SeqCst),
        3,
        "replay must not invoke the model"
    );
    app.followup(branch, ItemId::new(), PRIVATE.into(), None)
        .await
        .unwrap();
    let history = finished(&app, session, 2).await;
    assert!(matches!(
        history[1].0.state,
        TurnState::Finished {
            result: ash_core::TurnResult::Failed(_),
            ..
        }
    ));
    app.shutdown().await.unwrap();

    let text = logs.text();
    assert!(
        !text.contains(PRIVATE),
        "private input, output, arguments or errors entered diagnostics"
    );
    let lines: Vec<_> = text.lines().collect();
    for phase in [
        "queued",
        "admitted",
        "input_accepted",
        "confirmed",
        "item_confirmed",
        "finished",
    ] {
        assert!(
            lines
                .iter()
                .any(|line| line.contains(&format!("phase=\"{phase}\""))
                    && line.contains(&turn.to_string())
                    && line.contains(&session.to_string())),
            "missing correlated {phase}: {text}"
        );
    }
    for phase in [
        "model_prepared",
        "capacity_wait",
        "model_attempt",
        "retry_wait",
        "tool_attempt",
        "tool_returned",
    ] {
        assert!(
            lines
                .iter()
                .any(|line| line.contains(&format!("phase=\"{phase}\""))
                    && line.contains(&format!("execution_id={turn}"))
                    && line.contains(&session.to_string())),
            "missing execution scope for {phase}: {text}"
        );
    }
    for (phase, owner) in [("queued", pending_turn), ("item_confirmed", turn)] {
        assert!(
            lines
                .iter()
                .any(|line| line.contains(&format!("phase=\"{phase}\""))
                    && line.contains(&format!("item_id={injected}"))
                    && line.contains(&format!("turn_id={owner}"))
                    && line.contains(&format!("session_id={session}"))),
            "canonical input must correlate its pending and consuming turns: {text}"
        );
    }
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("phase=\"queued\""))
            .count(),
        3,
        "replay is not a new queued fact"
    );
    let phase_position = |phase: &str| text.find(&format!("phase=\"{phase}\"")).unwrap();
    assert!(phase_position("queued") < phase_position("admitted"));
    assert!(phase_position("admitted") < phase_position("input_accepted"));
    assert!(phase_position("input_accepted") < phase_position("model_attempt"));
    assert!(
        lines
            .iter()
            .any(|line| line.contains("phase=\"tool_returned\"")
                && line.contains(&format!("part_id={rejected_tool}"))
                && line.contains("failed=true")),
        "tool return classification must include output validation: {text}"
    );
    for outcome in ["stopped", "failed"] {
        assert!(
            lines
                .iter()
                .any(|line| line.contains("phase=\"model_returned\"")
                    && line.contains(&format!("outcome=\"{outcome}\""))),
            "missing model return classification {outcome}: {text}"
        );
    }
    assert!(text.contains("outcome=\"failed\""));
    assert!(text.contains("attempt=2"));
}
