use super::*;
use crate::{storage::collaboration::ChildRequest, App};
use ash_core::{
    InputMode, ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, SessionId,
    StopReason,
};
use futures::{stream, StreamExt};
use std::time::Duration;
use tokio::sync::Semaphore;

struct Model {
    parent: Semaphore,
    child: Semaphore,
    finished: Semaphore,
    release: Arc<Semaphore>,
    fail: Arc<Semaphore>,
}

impl ModelClient for Model {
    fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        let (input, _) = request.context.current().unwrap();
        assert!(request.tools.is_empty());
        let text = input.text();
        let body = text
            .split_once('\n')
            .map_or(text.as_str(), |(label, body)| {
                if body == "Execution failed." {
                    assert!(
                        label.starts_with("[agent_finished session_id=")
                            && label.contains(" execution_id=")
                    );
                } else {
                    assert!(label.starts_with("[agent session_id="));
                }
                body
            });
        match body {
            "root source" => self.parent.add_permits(1),
            "child source" => self.child.add_permits(1),
            "fail" => {
                self.child.add_permits(1);
                let release = self.fail.clone();
                return Ok(Box::pin(stream::once(async move {
                    release.acquire().await.unwrap().forget();
                    Err(ProtocolError::InvalidRequest(
                        "private upstream detail".into(),
                    ))
                })));
            }
            "to child" | "to root" | "Execution failed." => {
                self.finished.add_permits(1);
                return Ok(Box::pin(stream::iter([
                    Ok(ModelEvent::Text("processed message".into())),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ])));
            }
            other => panic!("unexpected input: {other}"),
        }
        let release = self.release.clone();
        Ok(Box::pin(
            stream::once(async move {
                release.acquire().await.unwrap().forget();
                Ok(ModelEvent::Stop(StopReason::EndTurn))
            })
            .chain(stream::empty()),
        ))
    }
}

async fn reached(gate: &Semaphore, count: u32) {
    tokio::time::timeout(Duration::from_secs(5), gate.acquire_many(count))
        .await
        .unwrap()
        .unwrap()
        .forget();
}

async fn send(app: &App, message: AgentMessage) -> Result<()> {
    app.store
        .send_agent_message(message, InputMode::Steer, Arc::from("fixture/text"), None)
        .await
}

fn model() -> Arc<Model> {
    Arc::new(Model {
        parent: Semaphore::new(0),
        child: Semaphore::new(0),
        finished: Semaphore::new(0),
        release: Arc::new(Semaphore::new(0)),
        fail: Arc::new(Semaphore::new(0)),
    })
}

#[tokio::test]
async fn agent_messages_require_active_consumed_sources_and_replay_without_wake() {
    let model = model();
    let (app, project) = App::session_fixture(model.clone()).await.unwrap();
    let root = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let unrelated = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let root_input = ItemId::new();
    app.send(
        root.branch_id,
        root_input,
        Input::user("root source"),
        InputMode::Followup,
    )
    .await
    .unwrap();
    reached(&model.parent, 1).await;
    let source = ChildSource {
        scope: root,
        item: root_input,
    };
    let first = ItemId::new();
    let created = app
        .store
        .create_child(
            ChildRequest {
                source,
                child: SessionId::new(),
                input_item: first,
                name: "child".into(),
                input: Input::user("child source"),
                workspace: None,
            },
            Arc::from("fixture/text"),
            None,
            None,
        )
        .await
        .unwrap();
    reached(&model.child, 1).await;

    let out = AgentMessage {
        source,
        target: created.scope,
        input_item: ItemId::new(),
        input: Input::user("to child"),
    };
    let back = AgentMessage {
        source: ChildSource {
            scope: created.scope,
            item: first,
        },
        target: root,
        input_item: ItemId::new(),
        input: Input::user("to root"),
    };
    for target in [root, unrelated] {
        let mut invalid = out.clone();
        invalid.target = target;
        assert!(matches!(
            send(&app, invalid).await,
            Err(AshError::App(AppError::Forbidden))
        ));
    }
    let mut unconsumed = out.clone();
    unconsumed.source.item = ItemId::new();
    assert!(matches!(
        send(&app, unconsumed).await,
        Err(AshError::App(AppError::Forbidden))
    ));
    let mut reused_creation = out.clone();
    reused_creation.input_item = first;
    reused_creation.input = Input::user("child source");
    assert!(matches!(
        send(&app, reused_creation).await,
        Err(AshError::App(AppError::Conflict))
    ));
    for message in [&out, &back] {
        send(&app, message.clone()).await.unwrap();
        let first = app.watch_session(message.target).await.unwrap();
        assert_eq!(first.snapshot().baseline.queue.total, 1);
        assert_eq!(
            first.snapshot().baseline.queue.entries[0].mode,
            InputMode::Steer
        );
        send(&app, message.clone()).await.unwrap();
        let second = app.watch_session(message.target).await.unwrap();
        assert_eq!(
            first.snapshot().baseline.queue.version,
            second.snapshot().baseline.queue.version
        );
    }
    let mut changed = out.clone();
    changed.input = Input::user("different bytes");
    assert!(matches!(
        send(&app, changed).await,
        Err(AshError::App(AppError::Conflict))
    ));
    let mut wrong_source_branch = out.clone();
    wrong_source_branch.source.scope.branch_id = ash_core::BranchId::new();
    assert!(matches!(
        send(&app, wrong_source_branch).await,
        Err(AshError::App(AppError::Conflict))
    ));

    model.release.add_permits(2);
    reached(&model.finished, 2).await;
    tokio::time::timeout(Duration::from_secs(5), app.drain(root.session_id))
        .await
        .unwrap()
        .unwrap();
    app.stop(root.session_id).await.unwrap();
    let cut = app
        .watch_session(root)
        .await
        .unwrap()
        .snapshot()
        .baseline
        .queue
        .version;
    send(&app, back.clone()).await.unwrap();
    assert_eq!(
        app.watch_session(root)
            .await
            .unwrap()
            .snapshot()
            .baseline
            .queue
            .version,
        cut
    );
    let mut new = back;
    new.input_item = ItemId::new();
    assert!(matches!(
        send(&app, new).await,
        Err(AshError::App(AppError::Busy))
    ));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn child_failure_wakes_idle_parent_once_with_public_error() {
    let model = model();
    let (app, project) = App::session_fixture(model.clone()).await.unwrap();
    let root = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let item = ItemId::new();
    app.send(
        root.branch_id,
        item,
        Input::user("root source"),
        InputMode::Followup,
    )
    .await
    .unwrap();
    reached(&model.parent, 1).await;
    let child = app
        .create_child(ChildRequest {
            source: ChildSource { scope: root, item },
            child: SessionId::new(),
            input_item: ItemId::new(),
            name: "worker".into(),
            input: Input::user("fail"),
            workspace: None,
        })
        .await
        .unwrap();
    reached(&model.child, 1).await;
    let mut watch = app
        .watch_session(root)
        .await
        .unwrap()
        .start_after_snapshot();
    model.release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(5), async {
        use crate::session_publication::{Delivery, Event};
        while let Some(Delivery::Batch(batch)) = watch.recv().await {
            if batch
                .events
                .iter()
                .any(|event| matches!(event, Event::ExecutionUpdated(None, ..)))
            {
                return;
            }
        }
        panic!("parent watch closed before finish");
    })
    .await
    .unwrap();
    model.fail.add_permits(1);
    reached(&model.finished, 1).await;
    tokio::time::timeout(Duration::from_secs(5), app.drain(root.session_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(model.finished.available_permits(), 0);
    assert_eq!(
        app.watch_session(root)
            .await
            .unwrap()
            .snapshot()
            .baseline
            .queue
            .total,
        0
    );
    assert!(matches!(
        app.watch_session(child.scope)
            .await
            .unwrap()
            .snapshot()
            .baseline
            .last_result,
        Some(crate::session_publication::ExecutionResult::Failed(_))
    ));
    app.shutdown().await.unwrap();
}
