use super::*;
use crate::{
    session_publication::{
        Delivery, Event, ExecutionOutcome, ExecutionResult, InputSource, MessageSource,
    },
    App,
};
use ash_core::{
    InputMode, ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, StopReason,
};
use futures::StreamExt;
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use tokio::sync::Semaphore;

struct Model {
    roots: AtomicUsize,
    children: AtomicUsize,
    accepted: Semaphore,
    finish: Arc<Semaphore>,
}
impl ModelClient for Model {
    fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        let (input, _) = request.context.current().unwrap();
        let answer = match input.content.last().unwrap().display_text().as_str() {
            "accepted parent input" => {
                assert_eq!(request.tools.len(), 1);
                self.roots.fetch_add(1, Ordering::SeqCst);
                self.accepted.add_permits(1);
                let finish = self.finish.clone();
                return Ok(Box::pin(
                    futures::stream::once(async move {
                        finish.acquire().await.unwrap().forget();
                        Ok(ModelEvent::Text("parent answer".into()))
                    })
                    .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                        StopReason::EndTurn,
                    ))])),
                ));
            }
            "first child input" => {
                assert!(request.tools.is_empty());
                self.children.fetch_add(1, Ordering::SeqCst);
                "child answer"
            }
            "Child execution ended.\n\nchild answer" => "parent received child result",
            other => panic!("unexpected model input: {other}"),
        };
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text(answer.into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn collaboration_creates_and_dispatches_durable_direct_child_without_public_mutation() {
    let model = Arc::new(Model {
        roots: AtomicUsize::new(0),
        children: AtomicUsize::new(0),
        accepted: Semaphore::new(0),
        finish: Arc::new(Semaphore::new(0)),
    });
    let (app, project) = App::arithmetic_fixture(model.clone(), Arc::new(Semaphore::new(0)))
        .await
        .unwrap();
    let root = SessionId::new();
    let scope = app.create_session(root, project, None).await.unwrap();
    let source = ItemId::new();
    let request = ChildRequest {
        source: ChildSource {
            scope,
            item: source,
        },
        child: SessionId::new(),
        input_item: ItemId::new(),
        name: "bounded worker".into(),
        input: Input::user("first child input"),
        workspace: None,
    };
    // A queue row is not an accepted source, even when its ID is correct.
    app.send(
        scope.branch_id,
        source,
        Input::user("accepted parent input"),
        InputMode::Inject,
    )
    .await
    .unwrap();
    assert!(app.create_child(request.clone()).await.is_err());
    app.resume(root).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), model.accepted.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let opening = app.watch_session(scope).await.unwrap();
    assert!(opening.snapshot().members.is_empty());
    let mut watch = opening.start_after_snapshot();
    let mut catalog = app.open_catalog().await.unwrap().start_after_snapshot();
    let receipt = app.create_child(request.clone()).await.unwrap();
    let Some(Delivery::Batch(batch)) = tokio::time::timeout(Duration::from_secs(3), catalog.recv())
        .await
        .unwrap()
    else {
        panic!("catalog closed")
    };
    assert!(matches!(&batch.events[..],
        [crate::session_publication::CatalogEvent::SessionsUpdated { sessions, removed }]
        if removed.is_empty() && sessions.len() == 2
            && sessions[0].session.id == root && sessions[0].child_count == 1
            && sessions[1].session.id == request.child && sessions[1].session.parent_id == Some(root)
    ));
    let published = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(delivery) = watch.recv().await {
            let Delivery::Batch(batch) = delivery else {
                panic!("root watch closed")
            };
            for event in batch.events.iter() {
                if let Event::MembersUpdated(rows) = event {
                    assert_eq!(rows.len(), 1);
                    assert_eq!(rows[0].session.id, receipt.scope.session_id);
                    return true;
                }
            }
        }
        false
    })
    .await
    .unwrap();
    assert!(published);
    assert_eq!(receipt.scope.session_id, request.child);
    assert_eq!(receipt.input_item, request.input_item);
    assert_eq!(app.create_child(request.clone()).await.unwrap(), receipt);
    let mut conflict = request.clone();
    conflict.name = "changed worker".into();
    assert!(matches!(
        app.create_child(conflict).await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        app.send(
            receipt.scope.branch_id,
            ItemId::new(),
            Input::user("not authorized"),
            InputMode::Followup
        )
        .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    assert!(matches!(
        app.resume(request.child).await,
        Err(AshError::App(AppError::Forbidden))
    ));
    model.finish.add_permits(1);
    tokio::time::timeout(Duration::from_secs(3), app.drain(root))
        .await
        .unwrap()
        .unwrap();
    let observed = app.watch_session(receipt.scope).await.unwrap();
    let child = observed.snapshot().summary.as_ref().unwrap();
    assert_eq!(child.session.parent_id, Some(root));
    assert_eq!(child.session.root_id, root);
    assert_eq!(child.session.project_id, project);
    assert_eq!(child.last_result, Some(ExecutionResult::Done));
    assert_eq!(observed.snapshot().members.len(), 1);
    assert_eq!(observed.snapshot().members[0].session.id, root);
    let root_view = app.watch_session(scope).await.unwrap();
    assert_eq!(
        root_view.snapshot().members.as_ref(),
        std::slice::from_ref(child)
    );
    let queue = &root_view.snapshot().baseline.queue;
    assert_eq!(queue.total, 1);
    let entry = &queue.entries[0];
    let InputSource::AgentFinished { report } = entry.source else {
        panic!("completion source missing")
    };
    assert_eq!(report.session_id, request.child);
    assert_eq!(report.result, ExecutionOutcome::Done);
    assert_eq!(entry.submission.original_mode, InputMode::Inject);
    assert!(app.withdraw(root, entry.id).await.is_err());
    let copy = SessionId::new();
    app.copy_session(root, copy, None).await.unwrap();
    app.copy_session(root, copy, None).await.unwrap();
    let summary = app.read_session(copy).await.unwrap();
    let copied_scope = BranchScope {
        session_id: copy,
        branch_id: summary.session.selected_branch_id,
    };
    let copied = app.watch_session(copied_scope).await.unwrap();
    let copied = copied.snapshot();
    assert!(copied.members.is_empty());
    assert_eq!(summary.child_count, 0);
    assert!(copied.baseline.execution_id.is_none());
    assert!(copied.baseline.queue.paused);
    let [copied_report] = copied.baseline.queue.entries.as_slice() else {
        panic!("expected only the copied completion notice");
    };
    assert_ne!(copied_report.id, entry.id);
    assert_eq!(copied_report.source, InputSource::AgentFinished { report });
    assert_eq!(
        app.read_session(request.child)
            .await
            .unwrap()
            .session
            .root_id,
        root
    );
    app.resume(root).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), app.drain(root))
        .await
        .unwrap()
        .unwrap();
    let pages = app
        .history(
            scope,
            crate::session::HistoryRead {
                cut: crate::session::HistoryCut::Head,
                direction: crate::session::HistoryDirection::Recent,
                limit: 20,
            },
        )
        .await
        .unwrap();
    assert_eq!(pages.items.iter().filter(|item| matches!(item,
        crate::session::HistoryItem::Message(message)
            if message.item.id == entry.id && matches!(message.source, MessageSource::AgentFinished { report: stored, .. } if stored == report)
    )).count(), 1);

    assert_eq!(app.read_session(root).await.unwrap().child_count, 1);
    assert!(app
        .open_catalog()
        .await
        .unwrap()
        .snapshot()
        .sessions
        .iter()
        .any(|row| row.session.id == request.child && row.current_step.is_some()));
    assert_eq!(model.roots.load(Ordering::SeqCst), 1);
    assert_eq!(model.children.load(Ordering::SeqCst), 1);
    app.stop(root).await.unwrap();
    assert_eq!(app.create_child(request.clone()).await.unwrap(), receipt);
    let mut new = request;
    new.child = SessionId::new();
    new.input_item = ItemId::new();
    assert!(matches!(
        app.create_child(new).await,
        Err(AshError::App(AppError::Busy))
    ));
    app.shutdown().await.unwrap();
}
