use super::*;
use crate::{session_publication::SummaryPhase, App};
use ash_core::{Input, InputMode, ItemId, ModelEvent, ModelRequest, ModelStream, ProtocolError};
use futures::{stream, StreamExt};
use std::time::Duration;
use tokio::sync::Semaphore;

const WAIT: Duration = Duration::from_secs(5);
const NEW_INPUT: &str = "new input that must not be summarized";
const SUMMARY: &str = "The four earlier exchanges established the state.";

struct Model {
    summarizing: Semaphore,
    release: Arc<Semaphore>,
    answered: Semaphore,
    fail: bool,
}

impl ModelClient for Model {
    fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        let input = request.context.current().unwrap().0.text();
        if input.starts_with("grow history ") {
            assert!(request.context.summary().is_none());
            return Ok(reply("a".repeat(17 * 1024)));
        }
        if input == NEW_INPUT {
            if self.fail {
                assert_eq!(request.context.history().len(), 4);
                assert!(request.context.summary().is_none());
            } else {
                assert!(request.context.history().is_empty());
                assert_eq!(request.context.summary(), Some(SUMMARY));
            }
            self.answered.add_permits(1);
            return Ok(reply("new answer".into()));
        }
        assert!(input.contains("grow history 0"));
        assert!(input.contains("grow history 3"));
        assert!(!input.contains(NEW_INPUT));
        self.summarizing.add_permits(1);
        let release = self.release.clone();
        let fail = self.fail;
        Ok(Box::pin(
            stream::once(async move {
                release.acquire().await.unwrap().forget();
                Ok(ModelEvent::Text(if fail {
                    String::new()
                } else {
                    SUMMARY.into()
                }))
            })
            .chain(stream::iter([Ok(ModelEvent::Stop(StopReason::EndTurn))])),
        ))
    }
}

fn reply(text: String) -> ModelStream {
    Box::pin(stream::iter([
        Ok(ModelEvent::Text(text)),
        Ok(ModelEvent::Stop(StopReason::EndTurn)),
    ]))
}

async fn reached(semaphore: &Semaphore) {
    tokio::time::timeout(WAIT, semaphore.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
}

async fn automatic_compaction(fail: bool) {
    let model = Arc::new(Model {
        summarizing: Semaphore::new(0),
        release: Arc::new(Semaphore::new(0)),
        answered: Semaphore::new(0),
        fail,
    });
    let (app, project) = App::build_fixture(
        model.clone(),
        21 * 1024,
        None,
        vec![],
        crate::HostTools::default(),
    )
    .await
    .unwrap();
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    for i in 0..4 {
        app.send(
            scope.branch_id,
            ItemId::new(),
            Input::user(format!("grow history {i}")),
            InputMode::Followup,
        )
        .await
        .unwrap();
        tokio::time::timeout(WAIT, app.drain(scope.session_id))
            .await
            .unwrap()
            .unwrap();
    }
    app.send(
        scope.branch_id,
        ItemId::new(),
        Input::user(NEW_INPUT),
        InputMode::Followup,
    )
    .await
    .unwrap();
    reached(&model.summarizing).await;
    assert_eq!(
        app.watch_session(scope)
            .await
            .unwrap()
            .snapshot()
            .baseline
            .queue
            .total,
        1
    );
    // A failed summary uses the same durable terminal transaction and cannot
    // enter another automatic attempt at that cut. The fake can fail fast if
    // the engine itself requests another summary sample.
    model.release.add_permits(8);
    reached(&model.answered).await;
    tokio::time::timeout(WAIT, app.drain(scope.session_id))
        .await
        .unwrap()
        .unwrap();
    let page = app
        .history(
            scope,
            crate::session::HistoryRead {
                cut: crate::session::HistoryCut::Head,
                direction: crate::session::HistoryDirection::Recent,
                limit: crate::session::HISTORY_PAGE_LIMIT,
            },
        )
        .await
        .unwrap();
    let phases: Vec<_> = page
        .items
        .iter()
        .filter_map(|item| match item {
            crate::session::HistoryItem::Summary(summary) => Some(summary.phase),
            _ => None,
        })
        .collect();
    assert_eq!(
        phases,
        [if fail {
            SummaryPhase::Failed
        } else {
            SummaryPhase::Finished
        }]
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn auto_compaction_keeps_pending_input_queued_until_summary_commits() {
    automatic_compaction(false).await;
}

#[tokio::test]
async fn auto_compaction_failure_keeps_the_prefix_without_a_second_attempt() {
    automatic_compaction(true).await;
}
