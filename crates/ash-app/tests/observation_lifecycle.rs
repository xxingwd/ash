//! Backend observation is passive: overload or disconnect never grants/cancels work.
use ash_agent::{AgentConfig, Profile};
use ash_app::{
    App, AppConfig, CreateAgent, GoalAction, Models, Observed, OperationId, Scope, Snapshot,
};
use ash_core::{
    AppError, ItemBody, ItemId, MessageContent, MessageSource, ModelClient, ModelEvent, ModelId,
    ModelRequest, ModelStream, ProtocolError, SessionId, StopReason, TurnState,
};
use futures::StreamExt;
use std::{
    future::Future,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Default)]
struct Model {
    gates: Mutex<Vec<Arc<Notify>>>,
    started: Notify,
}
impl ModelClient for Model {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let gate = Arc::new(Notify::new());
        self.gates.lock().unwrap().push(gate.clone());
        self.started.notify_one();
        Ok(Box::pin(
            futures::stream::once(async move {
                gate.notified().await;
                Ok(ModelEvent::Text(
                    "confirmed observer-independent answer".into(),
                ))
            })
            .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                StopReason::EndTurn,
            ))])),
        ))
    }
}
impl Model {
    fn calls(&self) -> usize {
        self.gates.lock().unwrap().len()
    }
    async fn reached(&self, count: usize) {
        within(async {
            while self.calls() < count {
                self.started.notified().await;
            }
        })
        .await;
    }
    fn release(&self, call: usize) {
        self.gates.lock().unwrap()[call].notify_one();
    }
}
async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .expect("observation fixture exceeded its bounded gate")
}
async fn open(data: &Path, model: Arc<Model>) -> App {
    let models = Models::from_config(serde_json::from_value(serde_json::json!({
        "providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}
    })).unwrap()).unwrap().with_client("fixture/model", model).unwrap();
    App::open(
        AppConfig {
            data_dir: data.into(),
            ..Default::default()
        },
        Arc::new(models),
    )
    .await
    .unwrap()
}
async fn root(app: &App, directory: &Path) -> SessionId {
    let project = app.create_project(directory.into(), None).await.unwrap();
    let session = SessionId::new();
    let profile = Profile::parse("fixture", "---\ndescription: Observation lifecycle fixture\ntools: \"\"\nskills: []\nmcp_servers: []\n---\nComplete only the explicit request.").unwrap();
    app.create_session_with_config(
        session,
        project.id,
        AgentConfig::new(ModelId::new("fixture/model"), Some(profile), None),
    )
    .await
    .unwrap();
    session
}
async fn submit(app: &App, session: SessionId) -> ItemId {
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let input = ItemId::new();
    app.followup(branch, input, "explicit pending task".into(), None)
        .await
        .unwrap();
    input
}
async fn snapshot(app: &App, scope: Scope) -> Snapshot {
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), 1, scope).await.unwrap();
    let Some(Observed::Snapshot { snapshot, .. }) = within(observer.recv()).await else {
        panic!("expected subscription snapshot");
    };
    app.release_observer(observer.id()).await.unwrap();
    snapshot
}
async fn states(app: &App, root: SessionId, child: SessionId) -> serde_json::Value {
    serde_json::json!([
        app.session(root).await.unwrap(),
        app.session(child).await.unwrap()
    ])
}

#[tokio::test]
async fn an_unread_overloaded_observer_does_not_cancel_execution_or_lose_confirmed_output() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session = root(&app, directory.path()).await;
    submit(&app, session).await;
    model.reached(1).await;
    let view = app.session(session).await.unwrap();
    let execution = view.active_turn_id.unwrap();
    let scope = Scope::Session {
        session_id: session,
    };
    let mut slow = app.observer().await.unwrap();
    app.subscribe(slow.id(), 1, scope.clone()).await.unwrap();
    // Never read the initial snapshot or any update. Each successful metadata
    // transaction emits a real Session change; 131 changes exceed the 128-item queue.
    for index in 0..131 {
        let before = app.session(session).await.unwrap().session;
        let title = format!("committed metadata {index}");
        app.rename_session(session, title.clone(), before.revision)
            .await
            .unwrap();
        let after = app.session(session).await.unwrap();
        assert_eq!(after.session.title.as_deref(), Some(title.as_str()));
        assert_eq!(after.session.revision, before.revision + 1);
        assert_eq!(after.active_turn_id, Some(execution));
    }
    let metadata = app.read_session(session).await.unwrap();
    assert_eq!(
        metadata
            .sessions
            .iter()
            .find(|view| view.session.id == session)
            .unwrap()
            .session
            .title
            .as_deref(),
        Some("committed metadata 130")
    );
    assert_eq!(model.calls(), 1);
    assert!(matches!(
        app.turn(execution).await.unwrap().state,
        TurnState::Running { .. }
    ));
    model.release(0);
    within(app.drain(session)).await.unwrap();
    let confirmed = app.turn(execution).await.unwrap();
    let history = app.export_history(session).await.unwrap();
    let items = &history
        .iter()
        .find(|(turn, _)| turn.id == execution)
        .unwrap()
        .1;
    let output = items.iter().find(|item| matches!(&item.body,
        ItemBody::Message { source: MessageSource::Assistant, content, .. }
        if content.iter().any(|part| matches!(part, MessageContent::Text { text } if text == "confirmed observer-independent answer")))).unwrap();
    assert_eq!(app.session(session).await.unwrap().active_turn_id, None);
    let fresh = snapshot(&app, scope).await;
    let observed = fresh
        .turns
        .iter()
        .find(|turn| turn.id == execution)
        .unwrap();
    assert_eq!(observed.state, confirmed.state);
    let public = fresh
        .items
        .iter()
        .find(|item| item.id == output.id)
        .unwrap();
    assert!(
        matches!(&public.body, ash_app::ItemPreview::Message { source: ash_app::MessageSourcePreview::Assistant, content, .. }
        if content.iter().any(|part| matches!(part, ash_app::MessageContentView::Text { text, truncated: false } if text == "confirmed observer-independent answer")))
    );
    assert_eq!(app.turn(execution).await.unwrap(), confirmed);
    assert_eq!(app.item(output.id).await.unwrap().as_ref(), output);
    assert_eq!(
        model.calls(),
        1,
        "fresh observation never starts another execution"
    );
    assert!(matches!(
        within(slow.recv()).await,
        Some(Observed::Closed {
            reason: AppError::Overloaded
        })
    ));
    assert!(within(slow.recv()).await.is_none());
    app.release_observer(slow.id()).await.unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn observer_drop_release_unsubscribe_and_reconnect_preserve_active_then_stopped_root_and_child_queues(
) {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session = root(&app, directory.path()).await;
    app.update_goal(
        session,
        0,
        GoalAction::Create {
            content: "passive observations are not authorization".into(),
        },
    )
    .await
    .unwrap();
    let goal = app
        .update_goal(session, 1, GoalAction::Activate {})
        .await
        .unwrap();
    let source = submit(&app, session).await;
    model.reached(1).await;
    let child = app
        .collaboration(session, source)
        .await
        .unwrap()
        .create(
            OperationId::new(),
            CreateAgent {
                name: "held child".into(),
                input: "explicit child task".into(),
                profile: None,
                request_id: None,
            },
        )
        .await
        .unwrap()
        .agent_id;
    model.reached(2).await;
    let root_queued = submit(&app, session).await;
    let child_queued = submit(&app, child).await;
    let active = states(&app, session, child).await;
    let dropped = app.observer().await.unwrap();
    let dropped_id = dropped.id();
    app.subscribe(
        dropped_id,
        1,
        Scope::Session {
            session_id: session,
        },
    )
    .await
    .unwrap();
    drop(dropped);
    // Releasing a dropped consumer is explicit host cleanup, not an Agent operation.
    app.release_observer(dropped_id).await.unwrap();
    let observer = app.observer().await.unwrap();
    app.subscribe(
        observer.id(),
        1,
        Scope::Session {
            session_id: session,
        },
    )
    .await
    .unwrap();
    app.unsubscribe(observer.id(), 1).await.unwrap();
    app.release_observer(observer.id()).await.unwrap();
    assert_eq!(states(&app, session, child).await, active);
    assert_eq!(model.calls(), 2);
    within(app.stop(session)).await.unwrap();
    let stopped = states(&app, session, child).await;
    for id in [session, child] {
        let view = app.session(id).await.unwrap();
        assert!(view.active_turn_id.is_none());
        assert!(!view.dispatch_enabled);
        assert!(view.queued > 0);
    }
    let project_id = app.session(session).await.unwrap().session.project_id;
    for scope in [
        Scope::Project { project_id },
        Scope::Session {
            session_id: session,
        },
        Scope::Session { session_id: child },
    ] {
        let fresh = snapshot(&app, scope).await;
        assert!(fresh
            .sessions
            .iter()
            .any(|view| view.session.id == session || view.session.id == child));
        assert_eq!(states(&app, session, child).await, stopped);
        assert_eq!(app.goal(session).await.unwrap(), goal);
        assert!(app.goal_continuation(session).await.unwrap().is_none());
        assert_eq!(model.calls(), 2);
    }
    for input in [root_queued, child_queued] {
        assert!(
            matches!(app.turn(app.item(input).await.unwrap().turn_id).await.unwrap().state, TurnState::Pending { first_item } if first_item == input),
            "reconnection must not consume pending input"
        );
    }
    app.shutdown().await.unwrap();
}
