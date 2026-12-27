use super::*;
use crate::{session_publication::TaskPhase, App};
use ash_core::{
    InputMode, ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, StopReason,
    ToolCallId,
};
use serde_json::json;
use std::time::Duration;
use tokio::sync::Semaphore;

struct Model;
fn call(id: &str, name: &str, args: serde_json::Value) -> ModelEvent {
    ModelEvent::ToolCall {
        id: ToolCallId::from_provider(id),
        name: name.into(),
        arguments: args.to_string(),
    }
}

impl ModelClient for Model {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, parts) = request.context.current().unwrap();
        let names: Vec<_> = request
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        let events = match (
            input.content.last().unwrap().display_text().as_str(),
            parts.is_empty(),
        ) {
            ("root prompt", true) => {
                for name in ["spawn_agent", "send_message", "start_background_task"] {
                    assert!(names.contains(&name));
                }
                vec![
                    call(
                        "root-spawn",
                        "spawn_agent",
                        json!({"name":"Worker","task":"child prompt"}),
                    ),
                    call(
                        "root-job",
                        "start_background_task",
                        json!({"job":"test_job"}),
                    ),
                ]
            }
            ("child prompt", true) => {
                assert!(names.contains(&"send_message"));
                assert!(!names.contains(&"spawn_agent"));
                vec![call(
                    "child-send",
                    "send_message",
                    json!({"message":"child followup"}),
                )]
            }
            _ => {
                for part in parts {
                    if let Some(call) = part.tool_call() {
                        assert!(call.result.is_ok(), "{call:?}");
                    }
                }
                vec![ModelEvent::Text("finished".into())]
            }
        };
        Ok(Box::pin(futures::stream::iter(
            events
                .into_iter()
                .chain([ModelEvent::Stop(StopReason::EndTurn)])
                .map(Ok),
        )))
    }
}

#[tokio::test]
async fn host_tools_delegate_send_and_run_registered_background_work() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let started = Arc::new(Semaphore::new(0));
        let release = Arc::new(Semaphore::new(0));
        let tools = Jobs::default()
            .with_job("test_job".into(), {
                let started = started.clone();
                let release = release.clone();
                move |cancel| {
                    let started = started.clone();
                    let release = release.clone();
                    async move {
                        started.add_permits(1);
                        tokio::select! {
                            _ = cancel.cancelled() => Err(AshError::Cancelled),
                            permit = release.acquire() => { permit.unwrap().forget(); Ok(()) }
                        }
                    }
                }
            })
            .unwrap();
        let (app, project) = App::build_fixture(
            Arc::new(Model),
            ash_agent::DEFAULT_MAX_CONTEXT_TOKENS,
            crate::Harness::new().plugin(Collaboration).plugin(tools),
        )
        .await
        .unwrap();
        let root = app
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap();
        app.send(
            root.branch_id,
            ItemId::new(),
            Input::user("root prompt"),
            InputMode::Followup,
        )
        .await
        .unwrap();
        started.acquire().await.unwrap().forget();
        assert_eq!(
            app.watch_session(root).await.unwrap().snapshot().tasks[0].phase,
            TaskPhase::Running
        );
        release.add_permits(1);
        app.drain(root.session_id).await.unwrap();
        let view = app.watch_session(root).await.unwrap();
        assert_eq!(view.snapshot().members.len(), 1);
        assert_eq!(view.snapshot().tasks[0].phase, TaskPhase::Finished);
        let page = app
            .history(
                root,
                crate::session::HistoryRead {
                    cut: crate::session::HistoryCut::Head,
                    direction: crate::session::HistoryDirection::Recent,
                    limit: 30,
                },
            )
            .await
            .unwrap();
        assert_eq!(page.tool_previews(), ["Worker · child prompt", "test_job"]);
        assert!(page.items.iter().any(|item| matches!(item,
            crate::session::HistoryItem::Message(message)
            if matches!(message.source, crate::session_publication::MessageSource::Agent { .. })
        )));
        app.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}
