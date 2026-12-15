use super::*;
use crate::execution::{self, ExecutionRequest};
use crate::session::{HistoryCut, HistoryDirection, HistoryRead, HISTORY_PAGE_LIMIT};
use crate::session_publication::CloseReason;
use ash_agent::engine::Limits;
use ash_core::{
    ModelClient, ModelEvent, ModelId, ModelRequest, ModelStream, ProtocolError, StopReason,
};
use futures::{stream, StreamExt};
use parking_lot::Mutex;
use tokio::sync::{oneshot, Semaphore};

struct GatedModel(End, Mutex<Option<oneshot::Receiver<()>>>);

impl ModelClient for GatedModel {
    fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        assert_eq!(
            request.context.current().unwrap().0.text(),
            "actual queued body"
        );
        let Some(release) = self.1.lock().take() else {
            assert!(matches!(self.0, End::Eof));
            return Ok(Box::pin(stream::iter([Ok(ModelEvent::Text("已".into()))])));
        };
        let end = self.0;
        Ok(Box::pin(
            stream::once(async { Ok(ModelEvent::Text("已".into())) }).chain(
                stream::once(async move {
                    release.await.unwrap();
                    match end {
                        End::Fail | End::Unknown => vec![Err(ProtocolError::InvalidResponse(
                            "PRIVATE PROVIDER DETAILS".into(),
                        ))],
                        End::Eof => vec![],
                        End::Complete | End::Cancel | End::MaxTokens => vec![
                            Ok(ModelEvent::Text("完成".into())),
                            Ok(ModelEvent::Stop(if matches!(end, End::MaxTokens) {
                                StopReason::MaxTokens
                            } else {
                                StopReason::EndTurn
                            })),
                        ],
                    }
                })
                .flat_map(stream::iter),
            ),
        ))
    }
}

#[derive(Clone, Copy)]
enum End {
    Complete,
    Cancel,
    Unknown,
    Fail,
    Eof,
    MaxTokens,
}

fn engine_fixture() -> (Connection, BranchScope) {
    let mut c = Connection::open_in_memory().unwrap();
    c.pragma_update(None, "foreign_keys", true).unwrap();
    ash_migrate::initialize_flat_preview(&c).unwrap();
    let project = ash_core::ProjectId::new();
    let session = crate::storage::configured_root(
        SessionId::new(),
        project,
        ash_agent::AgentConfig::new(ModelId::new("fixture"), None, None),
    );
    let tx = c.transaction().unwrap();
    tx.execute(
        "INSERT INTO projects(id,directory) VALUES(?1,'/fixture-only')",
        [project.to_string()],
    )
    .unwrap();
    crate::storage::session_access::insert_root(&tx, &session).unwrap();
    tx.commit().unwrap();
    (c, crate::storage::session_access::scope(&session))
}

async fn journey(end: End) {
    let (c, selected) = engine_fixture();
    let (store, worker) = Store::in_memory_fixture(c);
    let input = ItemId::new();
    store.initialize_sessions().await.unwrap();
    store
        .with_session(selected, move |c, repo| {
            repo.send_text(
                c,
                selected,
                input,
                ash_core::InputMode::Followup,
                "actual queued body",
            )
        })
        .await
        .unwrap();
    let opening = store.open_session(selected).await.unwrap();
    assert_eq!(opening.snapshot().baseline.execution_id, None);
    let watch_id = opening.snapshot().watch_id;
    let mut watch = opening.start_after_snapshot();
    let (release, gated) = oneshot::channel();
    let admitted = execution::admit(&store, selected, move |c, repo| {
        repo.start_execution(c, selected, input)
    })
    .await
    .unwrap();
    let cancellation = admitted.cancellation.clone();
    let driver = tokio::spawn(execution::run(
        store.clone(),
        Arc::new(GatedModel(end, Mutex::new(Some(gated)))),
        ExecutionRequest {
            tool: None,
            host_tools: None,
            child_models: None,
            workspace_context: crate::execution::WorkspaceContext::Disabled,
            configured_sources: None,
            context_window: ash_agent::DEFAULT_MAX_CONTEXT_TOKENS,
            root_id: selected.session_id,
            route: "fixture".into(),
            config: ash_agent::AgentConfig::new(ModelId::new("fixture"), None, None),
            limits: Limits {
                models: Arc::new(Semaphore::new(1)),
                tools: Arc::new(Semaphore::new(1)),
            },
        },
        admitted,
    ));
    let start = batch(&mut watch).await;
    let [Event::MessageAdded(claimed), Event::QueueUpdated(queue), Event::ExecutionUpdated(Some(execution), _, None), Event::TailUpdated(false)] =
        start.events.as_ref()
    else {
        panic!("expected atomic claim: {:?}", start.events);
    };
    assert_eq!(claimed.item.id, input);
    assert_eq!(queue.total, 0);
    let execution = *execution;
    let cut = claimed.item.position;
    let started = batch(&mut watch).await;
    let [Event::MessageStarted(draft)] = started.events.as_ref() else {
        panic!("expected draft: {:?}", started.events)
    };
    let (at, output) = (draft.item.position, draft.item.id);
    assert_eq!(draft.item.text.text.as_ref(), "已");
    let late = store
        .with_session(selected, move |c, repo| {
            let observed = repo.open(c, selected)?;
            assert_eq!(observed.snapshot().baseline.history_head, Some(cut));
            assert_eq!(observed.snapshot().baseline.live_items[0].item.id, output);
            assert_eq!(
                repo.history(
                    c,
                    selected,
                    HistoryRead {
                        cut: HistoryCut::Fixed(Some(cut)),
                        direction: HistoryDirection::Recent,
                        limit: HISTORY_PAGE_LIMIT
                    }
                )?
                .items
                .len(),
                1
            );
            let accepted = c
                .query_row("SELECT consumed_through FROM sessions", [], |r| {
                    r.get::<_, i64>(0)
                })
                .map_err(db)?;
            assert_eq!(accepted as u64, cut.get());
            if matches!(end, End::Unknown) {
                c.commit_hook(Some(|| true)).map_err(db)?;
            }
            Ok(observed)
        })
        .await
        .unwrap();
    let mut late = late.start_after_snapshot();
    match end {
        End::Cancel => cancellation.cancel(),
        _ => release.send(()).unwrap(),
    }
    // Drain retry batches while the engine backs off; no transient error may
    // enter history, and settlement of the last EOF draft must be incomplete.
    let mut final_batch = None;
    if matches!(end, End::Eof) {
        loop {
            let batch = tokio::time::timeout(Duration::from_secs(20), late.recv())
                .await
                .unwrap();
            let Some(Delivery::Batch(batch)) = batch else {
                panic!("expected a live batch")
            };
            match batch.events.as_ref() {
                [Event::MessageEnded(message), Event::ExecutionUpdated(Some(id), _, Some(retry))] =>
                {
                    assert_eq!(*id, execution);
                    assert_eq!(retry.error, ErrorInfo::Interrupted);
                    assert_eq!(
                        message.source,
                        MessageSource::Assistant { incomplete: true }
                    );
                }
                [Event::MessageStarted(_)] => {}
                [Event::MessageEnded(message), Event::ErrorAdded(error), Event::ExecutionUpdated(None, _, None), Event::ExecutionFinished(ExecutionResult::Failed(ErrorInfo::Interrupted)), Event::TailUpdated(true), Event::ExecutionElapsed(_)] =>
                {
                    final_batch = Some((message.clone(), error.clone()));
                    break;
                }
                other => panic!("unexpected EOF/retry events: {other:?}"),
            }
        }
    }
    let result = tokio::time::timeout(Duration::from_secs(5), driver)
        .await
        .unwrap()
        .unwrap();
    if matches!(end, End::Unknown) {
        assert!(matches!(
            result,
            Err(AshError::App(AppError::OutcomeUnknown))
        ));
        let delivery = tokio::time::timeout(Duration::from_secs(5), watch.recv())
            .await
            .unwrap();
        assert_eq!(
            delivery,
            Some(Delivery::Closed {
                watch_id,
                reason: CloseReason::StorageUnavailable
            })
        );
        store
            .with_session(selected, move |c, owner| {
                c.commit_hook(None::<fn() -> bool>).map_err(db)?;
                assert!(matches!(
                    owner.open(c, selected),
                    Err(AshError::App(AppError::StorageUnavailable))
                ));
                let mut fresh = SessionOwner::load(c, selected)?;
                let opening = fresh.open(c, selected)?;
                assert_eq!(opening.snapshot().baseline.execution_id, Some(execution));
                assert_eq!(opening.snapshot().baseline.history_head, Some(cut));
                assert!(fresh.confirmed_user_text(c, selected, at)?.is_none());
                drop(fresh);
                let mut recovered = SessionOwner::recover(c, selected)?;
                let recovered_head = recovered.open(c, selected)?.snapshot().baseline.history_head;
                let page = recovered.history(c, selected, HistoryRead { cut: HistoryCut::Fixed(recovered_head), direction: HistoryDirection::After(cut), limit: HISTORY_PAGE_LIMIT })?;
                assert!(matches!(page.items.as_slice(), [HistoryItem::Error(error)]
                    if error.error == ErrorInfo::Interrupted && error.id != output && error.position > at));
                Ok(())
            })
            .await
            .unwrap();
    } else if matches!(end, End::Fail | End::Eof) {
        let info = if matches!(end, End::Fail) {
            ErrorInfo::ExecutionFailed
        } else {
            ErrorInfo::Interrupted
        };
        assert_eq!(result.unwrap(), (execution, ExecutionOutcome::Failed(info)));
        let (ended, error) = if let Some(batch) = final_batch {
            batch
        } else {
            let failed = batch(&mut late).await;
            let [Event::MessageEnded(ended), Event::ErrorAdded(error), Event::ExecutionUpdated(None, _, None), Event::ExecutionFinished(ExecutionResult::Failed(reason)), Event::TailUpdated(true), Event::ExecutionElapsed(_)] =
                failed.events.as_ref()
            else {
                panic!("expected atomic failure: {:?}", failed.events);
            };
            assert_eq!(reason, &info);
            assert_eq!((ended.item.id, ended.item.position), (output, at));
            (ended.clone(), error.clone())
        };
        assert_eq!(visible_text(&ended.item.content), "已");
        assert_eq!(ended.source, MessageSource::Assistant { incomplete: true });
        assert_eq!(error.error, info);
        assert_ne!(error.id, ended.item.id);
        assert_eq!(error.position.get(), ended.item.position.get() + 1);
        store
            .call(move |c| {
                let mut cold = SessionOwner::load(c, selected)?;
                let snapshot = cold.open(c, selected)?;
                let base = &snapshot.snapshot().baseline;
                assert_eq!(base.history_head, Some(error.position));
                assert_eq!(base.last_result, Some(ExecutionResult::Failed(info)));
                assert!(
                    base.execution_id.is_none() && base.tail_closed && base.live_items.is_empty()
                );
                let page = cold.history(
                    c,
                    selected,
                    HistoryRead {
                        cut: HistoryCut::Fixed(Some(error.position)),
                        direction: HistoryDirection::After(ended.item.position),
                        limit: HISTORY_PAGE_LIMIT,
                    },
                )?;
                assert_eq!(page.items, [HistoryItem::Error(error.clone())]);
                assert_eq!(
                    cold.history(
                        c,
                        selected,
                        HistoryRead {
                            cut: HistoryCut::Fixed(Some(cut)),
                            direction: HistoryDirection::Recent,
                            limit: HISTORY_PAGE_LIMIT
                        }
                    )?
                    .items[0]
                        .id(),
                    input
                );
                assert!(cold
                    .confirmed_user_text(c, selected, error.position)?
                    .is_none());
                let (body, preview) = c
                    .query_row(
                        "SELECT body, preview FROM items WHERE kind='error'",
                        [],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                    )
                    .map_err(db)?;
                assert_eq!(
                    (body.as_str(), preview.as_str()),
                    (info.public().0, info.public().0)
                );
                Ok(())
            })
            .await
            .unwrap();
    } else {
        let cancelled = matches!(end, End::Cancel);
        assert_eq!(
            result.unwrap(),
            (
                execution,
                if cancelled {
                    ExecutionOutcome::Cancelled
                } else if matches!(end, End::MaxTokens) {
                    ExecutionOutcome::MaxTokens
                } else {
                    ExecutionOutcome::Done
                }
            )
        );
        let output_batch = batch(&mut late).await;
        let ended = if cancelled {
            let [Event::MessageEnded(message), Event::ExecutionUpdated(None, _, None), Event::ExecutionFinished(ExecutionResult::Cancelled), Event::TailUpdated(true), Event::ExecutionElapsed(_)] =
                output_batch.events.as_ref()
            else {
                panic!("expected atomic cancellation: {:?}", output_batch.events);
            };
            message.clone()
        } else {
            assert!(
                matches!(output_batch.events.as_ref(), [Event::MessageDelta { item_id, from_bytes: 3, delta }]
                if *item_id == output && delta.as_ref() == "完成")
            );
            let ended = batch(&mut late).await;
            let [Event::MessageEnded(message)] = ended.events.as_ref() else {
                panic!("expected confirmed text")
            };
            let expected = if matches!(end, End::MaxTokens) {
                ExecutionResult::MaxTokens
            } else {
                ExecutionResult::Done
            };
            assert!(matches!(
                batch(&mut late).await.events.as_ref(),
                [Event::ExecutionUpdated(None, held, None), Event::ExecutionFinished(result),
                    Event::TailUpdated(true), Event::ExecutionElapsed(_)] if held.is_empty() && *result == expected
            ));
            message.clone()
        };
        assert_eq!((ended.item.id, ended.item.position), (output, at));
        assert_eq!(
            ended.source,
            MessageSource::Assistant {
                incomplete: cancelled
            }
        );
        assert_eq!(
            visible_text(&ended.item.content),
            if cancelled { "已" } else { "已完成" }
        );
        store
            .with_session(selected, move |c, repo| {
                assert_eq!(
                    repo.history(
                        c,
                        selected,
                        HistoryRead {
                            cut: HistoryCut::Fixed(Some(at)),
                            direction: HistoryDirection::After(cut),
                            limit: HISTORY_PAGE_LIMIT
                        }
                    )?
                    .items,
                    [HistoryItem::Message(ended)]
                );
                assert_eq!(
                    repo.history(
                        c,
                        selected,
                        HistoryRead {
                            cut: HistoryCut::Fixed(Some(cut)),
                            direction: HistoryDirection::Recent,
                            limit: HISTORY_PAGE_LIMIT
                        }
                    )?
                    .items
                    .len(),
                    1
                );
                Ok(())
            })
            .await
            .unwrap();
    }
    store.close().await.unwrap();
    worker.join().unwrap();
}

#[tokio::test]
async fn actual_engine_streams_and_confirms_through_the_writer() {
    journey(End::Complete).await;
}

#[tokio::test]
async fn actual_engine_cancel_drains_and_settles_the_exposed_item() {
    journey(End::Cancel).await;
}

#[tokio::test]
async fn actual_engine_uncertain_commit_is_not_acknowledged() {
    journey(End::Unknown).await;
}

#[tokio::test]
async fn actual_engine_failure_settles_text_and_projects_one_sanitized_error() {
    journey(End::Fail).await;
}

#[tokio::test]
async fn actual_engine_eof_retries_before_one_terminal_failure() {
    journey(End::Eof).await;
}

#[tokio::test]
async fn actual_engine_output_limit_is_a_normal_stop() {
    journey(End::MaxTokens).await;
}

fn visible_text(content: &[crate::MessageContentView]) -> &str {
    let [crate::MessageContentView::Text { text, .. }] = content else {
        panic!("expected one text slot")
    };
    text
}

#[tokio::test]
async fn built_in_edit_publishes_and_persists_the_resolved_target() {
    struct EditModel;
    impl ModelClient for EditModel {
        fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
            let event = if request.context.current().unwrap().1.is_empty() {
                ModelEvent::ToolCall {
                    id: ash_core::ToolCallId::from_provider("edit-once"),
                    name: "edit".into(),
                    arguments: serde_json::json!({"path":"./fixture.txt", "edits":[{"oldText":"old","newText":"new"}]}).to_string(),
                }
            } else {
                ModelEvent::Text("done".into())
            };
            Ok(Box::pin(stream::iter([
                Ok(event),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("fixture.txt");
    std::fs::write(&path, "old").unwrap();
    let tool = ash_tools::tools(directory.path())
        .unwrap()
        .into_iter()
        .find(|tool| tool.name() == "edit")
        .unwrap();
    let (c, scope) = engine_fixture();
    let (store, worker) = Store::in_memory_fixture(c);
    store.initialize_sessions().await.unwrap();
    let input = ItemId::new();
    store
        .with_session(scope, move |c, repo| {
            repo.send_text(
                c,
                scope,
                input,
                ash_core::InputMode::Followup,
                "edit fixture",
            )
        })
        .await
        .unwrap();
    let mut watch = store
        .open_session(scope)
        .await
        .unwrap()
        .start_after_snapshot();
    let admitted = execution::admit(&store, scope, move |c, repo| {
        repo.start_execution(c, scope, input)
    })
    .await
    .unwrap();
    let (_, outcome) = execution::run(
        store.clone(),
        Arc::new(EditModel),
        ExecutionRequest {
            tool: Some(tool),
            host_tools: None,
            child_models: None,
            workspace_context: crate::execution::WorkspaceContext::Disabled,
            configured_sources: None,
            context_window: ash_agent::DEFAULT_MAX_CONTEXT_TOKENS,
            root_id: scope.session_id,
            route: "fixture".into(),
            config: ash_agent::AgentConfig::new(ModelId::new("fixture"), None, None),
            limits: Limits {
                models: Arc::new(Semaphore::new(1)),
                tools: Arc::new(Semaphore::new(1)),
            },
        },
        admitted,
    )
    .await
    .unwrap();
    assert_eq!(outcome, ExecutionOutcome::Done);
    let emitted = loop {
        if let Some(tool) = batch(&mut watch)
            .await
            .events
            .iter()
            .find_map(|event| match event {
                Event::ToolEnded(tool) => Some(tool.clone()),
                _ => None,
            })
        {
            break tool;
        }
    };
    let history = store
        .with_session(scope, move |c, repo| {
            repo.history(
                c,
                scope,
                HistoryRead {
                    cut: HistoryCut::Head,
                    direction: HistoryDirection::Recent,
                    limit: HISTORY_PAGE_LIMIT,
                },
            )
        })
        .await
        .unwrap();
    let persisted = history
        .items
        .into_iter()
        .find_map(|item| match item {
            HistoryItem::Tool(tool) => Some(tool),
            _ => None,
        })
        .unwrap();
    assert_eq!(persisted, emitted);
    assert_eq!(
        persisted.resource,
        Some(ash_core::ToolResource::Edit {
            path: path.canonicalize().unwrap().to_str().unwrap().into()
        })
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "new");
    store.close().await.unwrap();
    worker.join().unwrap();
}
