use super::*;
use futures::StreamExt;
use std::time::Duration;

struct OversizedAnswer {
    text: String,
    calls: AtomicUsize,
    started: Notify,
    release: Arc<Notify>,
}

impl OversizedAnswer {
    fn new(text: String) -> Arc<Self> {
        Arc::new(Self {
            text,
            calls: AtomicUsize::new(0),
            started: Notify::new(),
            release: Arc::new(Notify::new()),
        })
    }
}

impl ModelClient for OversizedAnswer {
    fn prepare(
        &self,
        request: ModelRequest,
    ) -> Result<ash_core::PreparedModelRequest<'_>, ProtocolError> {
        // Keep automatic compaction out of these completion/observation regressions.
        Ok(ash_core::PreparedModelRequest::with_estimate(
            ash_core::RequestEstimate {
                input_tokens: 100,
                output_reserve: None,
                payload_bytes: None,
                version: ash_core::REQUEST_ESTIMATE_VERSION,
            },
            move || self.stream(request.clone()),
        ))
    }

    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) > 0 {
            return Fake::new(false).stream(request);
        }
        self.started.notify_one();
        let release = self.release.clone();
        let text = self.text.clone();
        Ok(Box::pin(
            futures::stream::iter([Ok(ModelEvent::Text("prefix".into()))])
                .chain(futures::stream::once(async move {
                    release.notified().await;
                    Ok(ModelEvent::Text(text))
                }))
                .chain(futures::stream::iter([
                    Ok(ModelEvent::Usage(ash_core::ModelUsage {
                        input_tokens: Some(7),
                        output_tokens: Some(3),
                        complete: true,
                        ..Default::default()
                    })),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ])),
        ))
    }
}

#[tokio::test]
async fn oversized_completion_without_observers_keeps_running_queued_work() {
    let dir = tempfile::tempdir().unwrap();
    let model = OversizedAnswer::new("\"".repeat(5 * 1024 * 1024));
    let app = open(dir.path(), model.clone()).await;
    let session = root(&app, dir.path()).await;
    send(&app, session, ItemId::new(), "large answer".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), model.started.notified())
        .await
        .unwrap();
    let execution = app.session(session).await.unwrap().active_turn_id.unwrap();
    send(&app, session, ItemId::new(), "next answer".into(), None)
        .await
        .unwrap();
    model.release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), app.drain(session))
        .await
        .unwrap()
        .unwrap();

    let turn = app.turn(execution).await.unwrap();
    assert!(matches!(
        turn.state,
        ash_core::TurnState::Finished {
            result: TurnResult::Stopped(StopReason::EndTurn),
            ..
        }
    ));
    let history = app.export_history(session).await.unwrap();
    let (_, items) = history
        .iter()
        .find(|(turn, _)| turn.id == execution)
        .unwrap();
    let answer = items
        .iter()
        .find(|item| {
            matches!(
                &item.body,
                ItemBody::Message {
                    source: ash_core::MessageSource::Assistant,
                    ..
                }
            )
        })
        .unwrap();
    assert!(
        matches!(app.item_detail(session, session, turn.branch_id, answer.id).await,
        Err(AshError::App(AppError::ItemTooLarge { item_id })) if item_id == answer.id)
    );
    let view = app.session(session).await.unwrap();
    assert_eq!(view.active_turn_id, None);
    assert_eq!(view.queued, 0);
    assert_eq!(
        view.last_result,
        Some(TurnResult::Stopped(StopReason::EndTurn))
    );
    assert_eq!(model.calls.load(Ordering::SeqCst), 2);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn oversized_detail_query_does_not_close_any_observer() {
    let dir = tempfile::tempdir().unwrap();
    // Quotes expand to two JSON bytes; the complete detail exceeds its byte limit.
    let model = OversizedAnswer::new("\"".repeat(crate::DETAIL_BYTES / 2));
    let app = open(dir.path(), model.clone()).await;
    let session = root(&app, dir.path()).await;
    let project = app.session(session).await.unwrap().session.project_id;
    let other_session = SessionId::new();
    app.create_session(other_session, project, None, None)
        .await
        .unwrap();
    let mut affected = app.observer().await.unwrap();
    app.subscribe(
        affected.id(),
        Scope::Session {
            session_id: session,
        },
    )
    .await
    .unwrap();
    let mut unaffected = app.observer().await.unwrap();
    app.subscribe(
        unaffected.id(),
        Scope::Session {
            session_id: other_session,
        },
    )
    .await
    .unwrap();
    let project_observer = app.observer().await.unwrap();
    app.subscribe(
        project_observer.id(),
        Scope::Project {
            project_id: project,
        },
    )
    .await
    .unwrap();
    send(&app, session, ItemId::new(), "large answer".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), model.started.notified())
        .await
        .unwrap();
    let execution = app.session(session).await.unwrap().active_turn_id.unwrap();
    let item_id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match affected.recv().await {
                Some(Observed::Change { change, .. }) => {
                    if let Change::ItemsChanged {
                        turn_id, item_ids, ..
                    } = change.as_ref()
                    {
                        if *turn_id == execution {
                            let branch = app
                                .session(session)
                                .await
                                .unwrap()
                                .session
                                .selected_branch_id;
                            let items = app
                                .item_overviews(
                                    session,
                                    session,
                                    branch,
                                    execution,
                                    item_ids.clone(),
                                )
                                .await
                                .unwrap();
                            if let Some(item) = items.iter().find(|item| {
                                matches!(
                                    &item.body,
                                    crate::ItemPreview::Message {
                                        source: crate::MessageSourcePreview::Assistant,
                                        ..
                                    }
                                )
                            }) {
                                break item.id;
                            }
                        }
                    }
                }
                Some(Observed::Closed { reason }) => {
                    panic!("observer closed before detail read: {reason}")
                }
                None => panic!("observer ended before detail read"),
            }
        }
    })
    .await
    .unwrap();
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let live = app
        .item_detail(session, session, branch, item_id)
        .await
        .unwrap();
    assert_eq!(live.durability, crate::ItemDurability::Temporary);
    assert_eq!(live.turn_id, execution);
    model.release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match affected.recv().await {
                Some(Observed::Change { change, .. }) if matches!(change.as_ref(), Change::TurnChanged { turn_id, .. } if *turn_id == execution) => {
                    if matches!(anchored_turn(&app, session, execution).await.turns[0].state, ash_core::TurnState::Finished { .. }) { break; }
                },
                Some(Observed::Closed { reason }) => panic!("detail change closed the observation: {reason}"),
                None => panic!("observer ended before completion"),
                _ => {}
            }
        }
    }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), app.drain(session))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        app.turn(execution).await.unwrap().state,
        ash_core::TurnState::Finished {
            result: TurnResult::Stopped(StopReason::EndTurn),
            ..
        }
    ));
    assert!(
        matches!(app.item_detail(session, session, branch, item_id).await, Err(AshError::App(AppError::ItemTooLarge { item_id: id })) if id == item_id)
    );
    assert_eq!(*unaffected.closed.borrow(), None);
    assert_eq!(*project_observer.closed.borrow(), None);
    send(
        &app,
        other_session,
        ItemId::new(),
        "normal answer".into(),
        None,
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match unaffected.recv().await {
                Some(Observed::Change { change, .. }) => {
                    if let Change::TurnChanged {
                        session_id,
                        turn_id,
                    } = change.as_ref()
                    {
                        if matches!(
                            anchored_turn(&app, *session_id, *turn_id).await.turns[0].state,
                            ash_core::TurnState::Finished { .. }
                        ) {
                            break;
                        }
                    }
                }
                Some(Observed::Closed { reason }) => panic!("unrelated observer closed: {reason}"),
                None => panic!("unrelated observer ended"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(*project_observer.closed.borrow(), None);
    app.shutdown().await.unwrap();
}
