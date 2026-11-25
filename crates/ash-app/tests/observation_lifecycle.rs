//! Backend observation is passive: overload or disconnect never grants/cancels work.
use ash_agent::{AgentConfig, Profile};
use ash_app::{
    App, AppConfig, BotConfiguration, BotProfile, CreateAgent, CreateBot, GoalAction, HistoryLimit,
    Models, Observed, OperationId, Scope, Snapshot,
};
use ash_core::{
    AppError, BranchId, ItemBody, ItemId, MessageContent, MessageSource, ModelClient, ModelEvent,
    ModelId, ModelRequest, ModelStream, ProtocolError, SessionId, StopReason, TurnState,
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
async fn session_subscriptions_include_only_the_listed_owning_project() {
    let directory = tempfile::tempdir().unwrap();
    let app = open(&directory.path().join("data"), Arc::new(Model::default())).await;
    let owner = app
        .create_project(directory.path().into(), Some("Owning project".into()))
        .await
        .unwrap();
    let workspace_path = directory.path().join("workspace");
    std::fs::create_dir(&workspace_path).unwrap();
    let workspace = app.create_project(workspace_path, None).await.unwrap();
    let session_id = SessionId::new();
    app.create_session_in_workspace(
        session_id,
        owner.id,
        AgentConfig::new(ModelId::new("fixture/model"), None, None),
        workspace.id,
    )
    .await
    .unwrap();
    let bot_id = SessionId::new();
    let bot = app
        .create_bot(CreateBot {
            id: bot_id,
            config: BotConfiguration {
                name: "Hidden project Bot".into(),
                model: None,
                profile: BotProfile::builtin().unwrap(),
                allowed_projects: vec![],
                enabled: true,
            },
        })
        .await
        .unwrap();
    assert_eq!(bot.session.session.project_id, bot.workspace.id);

    let business = snapshot(&app, Scope::Session { session_id }).await;
    assert_eq!(business.projects, vec![owner.clone()]);
    let hidden = snapshot(&app, Scope::Session { session_id: bot_id }).await;
    assert!(hidden.projects.is_empty());
    assert_eq!(app.projects().await.unwrap(), vec![owner, workspace]);
    within(app.shutdown()).await.unwrap();
}

#[tokio::test]
async fn branch_replacement_preserves_history_limits_and_the_selected_queue() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session_id = root(&app, directory.path()).await;
    for call in 0..3 {
        submit(&app, session_id).await;
        model.reached(call + 1).await;
        model.release(call);
        within(app.drain(session_id)).await.unwrap();
    }
    let session = app.session(session_id).await.unwrap().session;
    let old_branch = session.selected_branch_id;
    let new_branch = BranchId::new();
    let end = app
        .read_session(session_id)
        .await
        .unwrap()
        .history
        .unwrap()
        .visible_cursor;
    app.fork(session_id, new_branch, end, session.revision)
        .await
        .unwrap();
    let queued = ItemId::new();
    app.inject(new_branch, queued, "pending on the new branch".into(), None)
        .await
        .unwrap();
    let revision = app.session(session_id).await.unwrap().session.revision;
    app.select_branch(session_id, old_branch, revision)
        .await
        .unwrap();

    let mut observer = app.observer().await.unwrap();
    let scope = Scope::Session { session_id };
    for (registration, limit) in [(1, 1), (2, 2), (3, 20)] {
        app.subscribe_with_limit(
            observer.id(),
            registration,
            scope.clone(),
            HistoryLimit::new(limit).unwrap(),
        )
        .await
        .unwrap();
        let Some(Observed::Snapshot { snapshot, .. }) = within(observer.recv()).await else {
            panic!("expected subscription baseline");
        };
        assert_eq!(snapshot.history.unwrap().branch_id, old_branch);
        assert!(snapshot.items.iter().all(|item| item.id != queued));
    }
    let revision = app.session(session_id).await.unwrap().session.revision;
    let change = app
        .select_branch(session_id, new_branch, revision)
        .await
        .unwrap();
    let full_history = change.snapshot.history.as_ref().unwrap();
    assert_eq!(full_history.turn_ids.len(), 3);
    let mut range_ids = std::collections::HashSet::new();
    for (id, count) in [(1, 1), (2, 2), (3, 3)] {
        let snapshot = within(async {
            while let Some(event) = observer.recv().await {
                if let Observed::Snapshot {
                    registration,
                    snapshot,
                    ..
                } = event
                {
                    assert_eq!(registration, id);
                    return snapshot;
                }
            }
            panic!("expected branch replacement for registration {id}");
        })
        .await;
        let history = snapshot.history.as_ref().unwrap();
        assert_eq!(history.branch_id, new_branch);
        assert_eq!(history.turn_ids, full_history.turn_ids[3 - count..]);
        assert_eq!(history.before, (count < 3).then_some(history.turn_ids[0]));
        assert!(range_ids.insert(history.range_id.clone()));
        assert!(range_ids.insert(snapshot.queue_range_id.unwrap()));
        assert_eq!(snapshot.projects, change.snapshot.projects);
        assert!(snapshot.turns.iter().any(
            |turn| matches!(turn.state, TurnState::Pending { first_item } if first_item == queued)
        ));
        assert!(snapshot.items.iter().any(|item| item.id == queued));
        if id == 3 {
            assert_eq!(history.range_id, full_history.range_id);
        }
    }
    assert_eq!(model.calls(), 3);
    within(app.shutdown()).await.unwrap();
}

#[tokio::test]
async fn settling_stop_publishes_the_root_once() {
    let directory = tempfile::tempdir().unwrap();
    let app = open(&directory.path().join("data"), Arc::new(Model::default())).await;
    let session_id = root(&app, directory.path()).await;
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), 1, Scope::Session { session_id })
        .await
        .unwrap();
    assert!(matches!(
        within(observer.recv()).await,
        Some(Observed::Snapshot { .. })
    ));

    within(app.stop(session_id)).await.unwrap();
    app.release_observer(observer.id()).await.unwrap();
    let mut stopped = Vec::new();
    while let Some(event) = within(observer.recv()).await {
        if let Observed::Change { change, .. } = event {
            if let ash_app::Change::Session { view } = change.as_ref() {
                stopped.push((view.session.id, view.stopping, view.dispatch_enabled));
            }
        }
    }
    assert_eq!(stopped, [(session_id, false, false)]);
    within(app.shutdown()).await.unwrap();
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
