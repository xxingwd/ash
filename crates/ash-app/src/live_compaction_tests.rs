use crate::{
    session::{HistoryCut, HistoryDirection, HistoryItem, HistoryRead, ItemDetail},
    session_publication::{Delivery, Event, ExecutionResult, SummaryPhase},
    App,
};
use ash_core::{
    Input, InputMode, ItemId, ModelClient, ModelContext, ModelEvent, ModelItem, ModelRequest,
    ModelStream, ProtocolError, SessionId, StopReason, ToolCallId,
};
use futures::{stream, StreamExt};
use std::{sync::Arc, time::Duration};
use tokio::sync::Semaphore;

const WAIT: Duration = Duration::from_secs(5);
const THOUGHT: &str = "I will add the two numbers.";
const ORIGINAL: &str = "original active job";
const LATER: &str = "input queued during summary";
const SUMMARY: &str = "The accepted original job calculated the result 42.";

struct Model {
    summarizing: Semaphore,
    release: Arc<Semaphore>,
}

impl ModelClient for Model {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let context = request.context;
        let (input, items) = context.current().unwrap();
        if request.tools.is_empty() {
            let prompt = input.text();
            assert!(prompt.contains(ORIGINAL));
            assert!(prompt.contains("42"));
            assert!(!prompt.contains(LATER));
            self.summarizing.add_permits(1);
            let release = self.release.clone();
            return Ok(Box::pin(
                stream::once(async move {
                    release.acquire().await.unwrap().forget();
                    Ok(ModelEvent::Text(SUMMARY.into()))
                })
                .chain(stream::iter([Ok(ModelEvent::Stop(StopReason::EndTurn))])),
            ));
        }
        let event = match input.text().as_str() {
            ORIGINAL if items.is_empty() => {
                return Ok(Box::pin(stream::iter([
                    Ok(ModelEvent::Reasoning(THOUGHT.into())),
                    Ok(ModelEvent::ToolCall {
                        id: ToolCallId::from_provider("add-42"),
                        name: "add".into(),
                        arguments: serde_json::json!({"a": 19, "b": 23, "label": "long tool output ".repeat(400)}).to_string(),
                    }),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ])));
            }
            ORIGINAL => {
                let [thought, tool, end] = items else {
                    panic!("expected a thought, tool and response end");
                };
                assert!(
                    matches!(thought.as_ref(), ModelItem::Thought { text, .. } if text == THOUGHT)
                );
                assert_eq!(tool.tool_call().unwrap().name, "add");
                assert_eq!(end.as_ref(), &ModelItem::ResponseEnd);
                return Ok(Box::pin(stream::iter([Err(ProtocolError::ContextLimit {
                    message: "fixture context limit".into(),
                })])));
            }
            LATER => {
                assert_eq!(context.summary(), Some(SUMMARY));
                assert_eq!(context.history().len(), 1);
                let (input, items) = &context.history()[0];
                assert_eq!(input.text(), ModelContext::continuation_input().text());
                assert!(items.iter().all(|item| item.tool_call().is_none()));
                ModelEvent::Text("later answer".into())
            }
            resumed if resumed == ModelContext::continuation_input().text() => {
                assert_eq!(context.summary(), Some(SUMMARY));
                assert!(items.is_empty());
                ModelEvent::Text("original answer".into())
            }
            other => panic!("unexpected request: {other}"),
        };
        Ok(Box::pin(stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

async fn scenario(stop: bool) {
    let model = Arc::new(Model {
        summarizing: Semaphore::new(0),
        release: Arc::new(Semaphore::new(0)),
    });
    let calls = Arc::new(Semaphore::new(0));
    let (app, project) = App::parallel_arithmetic_fixture(
        model.clone(),
        [Arc::new(Semaphore::new(3)), Arc::new(Semaphore::new(0))],
        Some([calls.clone(), Arc::new(Semaphore::new(0))]),
    )
    .await
    .unwrap();
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let mut watch = app
        .watch_session(scope)
        .await
        .unwrap()
        .start_after_snapshot();
    app.send(
        scope.branch_id,
        ItemId::new(),
        Input::user(ORIGINAL),
        InputMode::Followup,
    )
    .await
    .unwrap();
    tokio::time::timeout(WAIT, model.summarizing.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let summary = tokio::time::timeout(WAIT, async {
        loop {
            let Some(Delivery::Batch(batch)) = watch.recv().await else {
                panic!("watch closed before summary started");
            };
            if let Some(item) = batch.events.iter().find_map(|event| match event {
                Event::SummaryStarted(item) => Some(item.id),
                _ => None,
            }) {
                break item;
            }
        }
    })
    .await
    .unwrap();
    let view = app.watch_session(scope).await.unwrap();
    let before = &view.snapshot().baseline;
    let execution = before.execution_id.unwrap();
    assert_eq!(before.live_summary.as_ref().unwrap().id, summary);
    assert_eq!(
        before.live_summary.as_ref().unwrap().phase,
        SummaryPhase::Running
    );
    let queued = ItemId::new();
    app.send(
        scope.branch_id,
        queued,
        Input::user(LATER),
        InputMode::Inject,
    )
    .await
    .unwrap();
    let view = app.watch_session(scope).await.unwrap();
    assert_eq!(view.snapshot().baseline.execution_id, Some(execution));
    assert_eq!(view.snapshot().baseline.queue.entries[0].id, queued);
    if stop {
        tokio::time::timeout(WAIT, app.stop(scope.session_id))
            .await
            .unwrap()
            .unwrap();
    } else {
        model.release.add_permits(1);
        tokio::time::timeout(WAIT, app.drain(scope.session_id))
            .await
            .unwrap()
            .unwrap();
    }
    let view = app.watch_session(scope).await.unwrap();
    assert!(view.snapshot().baseline.execution_id.is_none());
    assert_eq!(view.snapshot().baseline.queue.entries[0].id, queued);
    assert_eq!(
        view.snapshot().baseline.last_result,
        Some(if stop {
            ExecutionResult::Cancelled
        } else {
            ExecutionResult::Done
        })
    );
    let history = app
        .history(
            scope,
            HistoryRead {
                cut: HistoryCut::Head,
                direction: HistoryDirection::Recent,
                limit: 16,
            },
        )
        .await
        .unwrap();
    let process = history
        .items
        .iter()
        .filter(|item| matches!(item, HistoryItem::Reasoning(_) | HistoryItem::Tool(_)))
        .collect::<Vec<_>>();
    assert!(
        matches!(process.as_slice(), [HistoryItem::Reasoning(thought), HistoryItem::Tool(_)] if !thought.incomplete)
    );
    assert!(history.items.iter().any(|item| matches!(item, HistoryItem::Summary(item)
        if item.id == summary && item.phase == if stop { SummaryPhase::Cancelled } else { SummaryPhase::Finished })));
    if !stop {
        assert!(matches!(app.item_detail(scope, summary).await.unwrap(),
            Some(ItemDetail::Summary(crate::session::SummaryDetail::Finished { text, .. })) if text == SUMMARY));
        app.resume(scope.session_id).await.unwrap();
        tokio::time::timeout(WAIT, app.drain(scope.session_id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            app.watch_session(scope)
                .await
                .unwrap()
                .snapshot()
                .baseline
                .queue
                .total,
            0
        );
    }
    assert_eq!(
        calls.available_permits(),
        1,
        "confirmed tools must not rerun"
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn live_compaction_replays_the_summary_without_consuming_queued_input() {
    scenario(false).await;
}

#[tokio::test]
async fn live_compaction_stop_settles_only_the_summary_and_active_execution() {
    scenario(true).await;
}
