use super::*;
use ash_core::{Input, InputMode, ModelEvent, ModelRequest, ModelStream, ToolCallId};
use std::{path::PathBuf, time::Duration};
use tokio::sync::Semaphore;

struct RejectOnce {
    path: PathBuf,
    calls: std::sync::atomic::AtomicUsize,
}

impl ModelClient for RejectOnce {
    fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        let call = self
            .calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (_, output) = request.context.current().unwrap();
        assert!(request
            .system
            .as_deref()
            .unwrap()
            .contains("old fixture instructions"));
        let event = match call {
            0 => {
                assert!(output.is_empty());
                std::fs::write(&self.path, "new fixture instructions").unwrap();
                ModelEvent::ToolCall {
                    id: ToolCallId::from_provider("never-run"),
                    name: "add".into(),
                    arguments: r#"{"a":1,"b":2}"#.into(),
                }
            }
            1 => {
                use ash_core::ModelItem;
                assert!(matches!(output, [rejected, end, changed, reset]
                    if rejected.tool_call().is_some_and(|tool| tool.result.as_ref().unwrap_err() == engine::TOOL_CONTEXT_CHANGED)
                    && matches!(end.as_ref(), ModelItem::ResponseEnd)
                    && matches!(changed.as_ref(), ModelItem::Context(record) if record.text.contains("new fixture instructions"))
                    && matches!(reset.as_ref(), ModelItem::ContinuationReset)));
                ModelEvent::Text("continued without running arithmetic".into())
            }
            _ => panic!("unexpected extra response"),
        };
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn engine_rejects_the_whole_tool_batch_before_it_runs_when_context_changes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("AGENTS.md");
    std::fs::write(&path, "old fixture instructions").unwrap();
    let model = Arc::new(RejectOnce {
        path,
        calls: Default::default(),
    });
    let (app, _) =
        crate::App::workspace_arithmetic_fixture(model.clone(), Arc::new(Semaphore::new(0)))
            .await
            .unwrap();
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let scope = app
        .create_session(SessionId::new(), project.id, None)
        .await
        .unwrap();
    app.send(
        scope.branch_id,
        ItemId::new(),
        Input::user("fixture"),
        InputMode::Followup,
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), app.drain(scope.session_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(model.calls.load(std::sync::atomic::Ordering::Relaxed), 2);
    assert_eq!(
        app.read_session(scope.session_id)
            .await
            .unwrap()
            .last_result,
        Some(crate::session_publication::ExecutionResult::Done)
    );
    app.shutdown().await.unwrap();
}
