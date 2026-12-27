use super::*;
use crate::session_publication::{BranchScope, ExecutionResult};
use crate::App;
use ash_core::{
    Input, InputMode, ItemId, ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError,
    StopReason,
};
use futures::{stream, StreamExt};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Semaphore;

fn request(enabled: bool, grants: Vec<ProjectId>) -> CreateBot {
    CreateBot {
        id: SessionId::new(),
        config: BotConfiguration {
            name: " Local assistant ".into(),
            model: None,
            profile: BotProfile::builtin().unwrap(),
            allowed_projects: grants,
            enabled,
        },
    }
}

struct TestModel {
    calls: AtomicUsize,
    active: Semaphore,
}

impl Default for TestModel {
    fn default() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            active: Semaphore::new(0),
        }
    }
}

impl ModelClient for TestModel {
    fn stream(&self, r: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        assert!(
            r.tools.is_empty(),
            "Bot must not inherit the ordinary fixture tool"
        );
        let (input, _) = r.context.current().unwrap();
        let events = match self.calls.fetch_add(1, Ordering::SeqCst) {
            0 => {
                assert_eq!(input, &Input::user("to be stopped"));
                self.active.add_permits(1);
                return Ok(Box::pin(
                    stream::iter([Ok(ModelEvent::Text("partial".into()))]).chain(stream::pending()),
                ));
            }
            1 => {
                assert_eq!(input, &Input::user("kept in queue"));
                [
                    Ok(ModelEvent::Text("processed".into())),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ]
            }
            _ => panic!("unexpected execution"),
        };
        Ok(Box::pin(stream::iter(events)))
    }
}

#[tokio::test]
async fn catalog_signals_committed_bot_membership_and_configuration() {
    use crate::session_publication::{CatalogEvent, Delivery};
    let (app, project) = App::session_fixture(Arc::new(TestModel::default()))
        .await
        .unwrap();
    let mut catalog = app.open_catalog().await.unwrap().start_after_snapshot();
    let req = request(false, vec![project]);
    let created = app.create_bot(req.clone()).await.unwrap();
    let Some(Delivery::Batch(batch)) = catalog.recv().await else {
        panic!("missing Bot creation");
    };
    assert!(
        matches!(&*batch.events, [CatalogEvent::BotSessionsUpdated { sessions, removed }] if sessions.len() == 1 && sessions[0].session.id == req.id && removed.is_empty())
    );
    let Some(Delivery::Batch(batch)) = catalog.recv().await else {
        panic!("missing Bot invalidation");
    };
    assert_eq!(&*batch.events, &[CatalogEvent::BotsUpdated]);
    app.create_bot(req.clone()).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(30), catalog.recv())
            .await
            .is_err()
    );
    let mut config = created.configuration;
    config.name = "Updated".into();
    let updated = app
        .update_bot(req.id, config, created.session.session.revision)
        .await
        .unwrap();
    let Some(Delivery::Batch(batch)) = catalog.recv().await else {
        panic!("missing Bot update");
    };
    assert!(
        matches!(&*batch.events, [CatalogEvent::BotSessionsUpdated { sessions, removed }] if sessions.len() == 1 && sessions[0].session.id == req.id && removed.is_empty())
    );
    let Some(Delivery::Batch(batch)) = catalog.recv().await else {
        panic!("missing Bot update invalidation");
    };
    assert_eq!(&*batch.events, &[CatalogEvent::BotsUpdated]);
    app.delete_bot(req.id, updated.session.session.revision)
        .await
        .unwrap();
    let Some(Delivery::Batch(batch)) = catalog.recv().await else {
        panic!("missing Bot deletion");
    };
    assert!(
        matches!(&*batch.events, [CatalogEvent::BotSessionsUpdated { sessions, removed }] if sessions.is_empty() && removed == &[req.id])
    );
    let Some(Delivery::Batch(batch)) = catalog.recv().await else {
        panic!("missing Bot removal invalidation");
    };
    assert_eq!(&*batch.events, &[CatalogEvent::BotsUpdated]);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_management_owns_its_workspace_and_fences_configuration_edits() {
    let (app, project) = App::session_fixture(Arc::new(TestModel::default()))
        .await
        .unwrap();
    let req = request(true, vec![project]);
    let created = app.create_bot(req.clone()).await.unwrap();
    let branch = created.session.session.selected_branch_id;
    let workspace = created.workspace.id;
    assert_eq!(created.configuration.name, "Local assistant");
    assert_eq!(
        app.bot(req.id).await.unwrap().configuration.name,
        "Local assistant",
        "the normalized name must survive the first read after creation",
    );
    assert_eq!(
        app.create_bot(req.clone())
            .await
            .unwrap()
            .configuration
            .name,
        "Local assistant",
        "an exact creation replay must return the persisted name",
    );
    assert_eq!(created.configuration.allowed_projects, [project]);
    assert_eq!(created.session.session.project_id, workspace);
    assert_eq!(app.bots().await.unwrap().len(), 1);
    assert!(app
        .open_catalog()
        .await
        .unwrap()
        .snapshot()
        .projects
        .iter()
        .all(|p| p.id != workspace));
    assert!(matches!(
        app.create_session(SessionId::new(), workspace, None).await,
        Err(AshError::App(AppError::Forbidden))
    ));
    assert!(matches!(
        app.create_bot(request(true, vec![workspace])).await,
        Err(AshError::App(AppError::Forbidden))
    ));
    assert_eq!(
        app.bots().await.unwrap().len(),
        1,
        "a rejected grant must roll back creation"
    );
    let mut edited = created.configuration;
    edited.name = "Updated".into();
    edited.model = Some("fixture/text".into());
    let updated = app.update_bot(req.id, edited.clone(), 0).await.unwrap();
    assert_eq!(updated.session.session.revision, 1);
    assert!(matches!(
        app.update_bot(req.id, edited, 0).await,
        Err(AshError::App(AppError::Conflict))
    ));
    let replay = app.create_bot(req.clone()).await.unwrap();
    assert_eq!(replay.session.session.selected_branch_id, branch);
    assert_eq!(replay.configuration.name, "Updated");
    let mut different = req;
    different.config.enabled = false;
    assert!(matches!(
        app.create_bot(different).await,
        Err(AshError::App(AppError::Conflict))
    ));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_pause_keeps_followup_without_dispatch_until_explicit_enable() {
    let model = Arc::new(TestModel::default());
    let (app, _) = App::arithmetic_fixture(model.clone(), Arc::new(Semaphore::new(0)))
        .await
        .unwrap();
    let req = request(true, vec![]);
    let created = app.create_bot(req.clone()).await.unwrap();
    use crate::session_publication::{CatalogEvent, Delivery, SessionStatus};
    let opening = app.open_catalog().await.unwrap();
    assert!(opening
        .snapshot()
        .sessions
        .iter()
        .all(|row| row.session.id != req.id));
    assert_eq!(opening.snapshot().bots[0].status, SessionStatus::Idle);
    let mut catalog = opening.start_after_snapshot();
    let scope = BranchScope {
        session_id: req.id,
        branch_id: created.session.session.selected_branch_id,
    };
    app.send(
        scope.branch_id,
        ItemId::new(),
        Input::user("to be stopped"),
        InputMode::Followup,
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(3), model.active.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let Some(Delivery::Batch(batch)) = catalog.recv().await else { panic!("catalog closed"); };
            if batch.events.iter().any(|event| matches!(event, CatalogEvent::BotSessionsUpdated { sessions, .. } if sessions.iter().any(|row| row.session.id == req.id && row.status == SessionStatus::Running))) { break; }
        }
    }).await.unwrap();
    let paused = app.set_bot_enabled(req.id, false).await.unwrap();
    assert!(!paused.configuration.enabled);
    assert!(!paused.dispatch_enabled);
    tokio::time::timeout(Duration::from_secs(3), app.drain(req.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        app.bot(req.id).await.unwrap().session.last_result,
        Some(ExecutionResult::Cancelled)
    );
    app.send(
        scope.branch_id,
        ItemId::new(),
        Input::user("kept in queue"),
        InputMode::Followup,
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(3), app.drain(req.id))
        .await
        .unwrap()
        .unwrap();
    let waiting = app.bot(req.id).await.unwrap();
    assert_eq!(waiting.session.queued, 1);
    assert!(!waiting.dispatch_enabled);
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    app.set_bot_enabled(req.id, true).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), app.drain(req.id))
        .await
        .unwrap()
        .unwrap();
    let done = app.bot(req.id).await.unwrap();
    assert_eq!(done.session.last_result, Some(ExecutionResult::Done));
    assert_eq!(done.session.queued, 0);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let Some(Delivery::Batch(batch)) = catalog.recv().await else { panic!("catalog closed"); };
            if batch.events.iter().any(|event| matches!(event, CatalogEvent::BotSessionsUpdated { sessions, .. } if sessions.iter().any(|row| row.session.id == req.id && row.status == SessionStatus::Idle && row.last_result == Some(ExecutionResult::Done)))) { break; }
        }
    }).await.unwrap();
    let snapshot = app.open_catalog().await.unwrap();
    assert_eq!(
        snapshot.snapshot().bots[0].last_result,
        Some(ExecutionResult::Done)
    );
    assert_eq!(model.calls.load(Ordering::SeqCst), 2);
    app.stop(req.id).await.unwrap();
    assert!(!app.bot(req.id).await.unwrap().configuration.enabled);
    app.resume(req.id).await.unwrap();
    assert!(app.bot(req.id).await.unwrap().configuration.enabled);
    app.shutdown().await.unwrap();
}

struct TreeModel {
    start: Semaphore,
    resumed: AtomicUsize,
}

impl ModelClient for TreeModel {
    fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        let text = request
            .context
            .current()
            .unwrap()
            .0
            .content
            .last()
            .unwrap()
            .display_text();
        match text.as_str() {
            "root source" | "inherited child" | "granted child" => {
                self.start.add_permits(1);
                Ok(Box::pin(stream::pending()))
            }
            "Child execution was cancelled." => Ok(Box::pin(stream::iter([
                Ok(ModelEvent::Text("noted".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ]))),
            "queued at root" | "inherited next" | "granted next" => {
                self.resumed.fetch_add(1, Ordering::SeqCst);
                Ok(Box::pin(stream::iter([
                    Ok(ModelEvent::Text("finished".into())),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ])))
            }
            other => panic!("unexpected input: {other}"),
        }
    }
}

async fn tree_started(model: &TreeModel, number: u32) {
    tokio::time::timeout(Duration::from_secs(5), model.start.acquire_many(number))
        .await
        .unwrap()
        .unwrap()
        .forget();
}

async fn tree_drained(app: &App, root: SessionId) {
    tokio::time::timeout(Duration::from_secs(5), app.drain(root))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn bot_tree_pauses_every_member_and_resumes_only_current_workspace_grants() {
    use super::super::{
        agent_messages::AgentMessage,
        collaboration::{ChildRequest, ChildSource},
    };
    let model = Arc::new(TreeModel {
        start: Semaphore::new(0),
        resumed: AtomicUsize::new(0),
    });
    let (app, grant) = App::session_fixture(model.clone()).await.unwrap();
    let request = request(true, vec![grant]);
    let bot = app.create_bot(request.clone()).await.unwrap();
    let root = session_access::scope(&bot.session.session);
    let source = ChildSource {
        scope: root,
        item: ItemId::new(),
    };
    app.send(
        root.branch_id,
        source.item,
        Input::user("root source"),
        InputMode::Followup,
    )
    .await
    .unwrap();
    tree_started(&model, 1).await;

    let create = |name: &str, workspace| ChildRequest {
        source,
        child: SessionId::new(),
        input_item: ItemId::new(),
        name: name.into(),
        input: Input::user(name),
        workspace,
    };
    let other = app
        .create_bot(CreateBot {
            id: SessionId::new(),
            config: request.config.clone(),
        })
        .await
        .unwrap();
    assert!(matches!(
        app.create_child(create("forbidden", Some(other.workspace.id)))
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    let inherited = app
        .create_child(create("inherited child", None))
        .await
        .unwrap();
    let granted_request = create("granted child", Some(grant));
    let granted = app.create_child(granted_request.clone()).await.unwrap();
    tree_started(&model, 2).await;
    for (child, message) in [(inherited, "inherited next"), (granted, "granted next")] {
        app.send_agent_message(AgentMessage {
            source,
            target: child.scope,
            input_item: ItemId::new(),
            input: Input::user(message),
        })
        .await
        .unwrap();
    }
    let back = AgentMessage {
        source: ChildSource {
            scope: inherited.scope,
            item: inherited.input_item,
        },
        target: root,
        input_item: ItemId::new(),
        input: Input::user("queued at root"),
    };
    app.send_agent_message(back.clone()).await.unwrap();
    let mut revoke = bot.configuration.clone();
    revoke.allowed_projects.clear();
    assert!(matches!(
        app.update_bot(root.session_id, revoke, bot.session.session.revision)
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    assert_eq!(
        app.bot(root.session_id)
            .await
            .unwrap()
            .configuration
            .allowed_projects,
        [grant]
    );

    app.set_bot_enabled(root.session_id, false).await.unwrap();
    // Drain and Stop have different barriers; wait for the committed Stop to retire.
    tokio::time::timeout(Duration::from_secs(5), app.stop(root.session_id))
        .await
        .unwrap()
        .unwrap();
    for member in [root, inherited.scope, granted.scope] {
        assert!(app
            .store
            .dispatch_state(member.session_id)
            .await
            .unwrap()
            .is_paused());
    }
    assert_eq!(model.resumed.load(Ordering::SeqCst), 0);
    assert_eq!(app.create_child(granted_request).await.unwrap(), granted);
    app.send_agent_message(back).await.unwrap();
    let paused = app.bot(root.session_id).await.unwrap();
    let mut narrowed = paused.configuration;
    narrowed.allowed_projects.clear();
    app.update_bot(root.session_id, narrowed, paused.session.session.revision)
        .await
        .unwrap();
    app.resume(root.session_id).await.unwrap();
    tree_drained(&app, root.session_id).await;
    assert_eq!(model.resumed.load(Ordering::SeqCst), 2);
    assert!(app
        .store
        .dispatch_state(granted.scope.session_id)
        .await
        .unwrap()
        .is_paused());
    assert_eq!(
        app.watch_session(granted.scope)
            .await
            .unwrap()
            .snapshot()
            .baseline
            .queue
            .total,
        1
    );
    assert_eq!(
        app.watch_session(inherited.scope)
            .await
            .unwrap()
            .snapshot()
            .baseline
            .queue
            .total,
        0
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_routes_main_and_child_independently_and_keeps_overrides_on_restart() {
    use super::super::collaboration::{ChildRequest, ChildSource};
    use crate::{AppConfig, Models};

    let dir = tempfile::tempdir().unwrap();
    let client = || {
        Arc::new(TreeModel {
            start: Semaphore::new(0),
            resumed: AtomicUsize::new(0),
        })
    };
    let first = client();
    let second = client();
    let models = Arc::new(Models::from_config(serde_json::from_value(serde_json::json!({
        "providers":{"fixture":{"models":{"a":{"protocol":"openai"},"b":{"protocol":"openai"}}}}
    })).unwrap()).unwrap()
        .with_client("fixture/a", first.clone()).unwrap()
        .with_client("fixture/b", second.clone()).unwrap());
    let config = AppConfig {
        data_dir: dir.path().to_owned(),
        model: Some("fixture/a".into()),
        ..Default::default()
    };
    let app = App::open(config.clone(), models.clone()).await.unwrap();
    let req = request(true, vec![]);
    let bot = app.create_bot(req.clone()).await.unwrap();
    let scope = session_access::scope(&bot.session.session);
    let rev = bot.session.session.revision;
    assert!(matches!(
        app.set_model(req.id, "fixture/missing".into(), rev).await,
        Err(AshError::App(AppError::Forbidden))
    ));
    app.set_model(req.id, "fixture/b".into(), rev)
        .await
        .unwrap();
    assert!(matches!(
        app.set_child_model(req.id, Some("fixture/a".into()), rev)
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    app.set_child_default_model(Some("fixture/b".into()))
        .await
        .unwrap();
    app.set_child_model(req.id, Some("fixture/a".into()), rev + 1)
        .await
        .unwrap();
    app.shutdown().await.unwrap();

    let app = App::open(config, models).await.unwrap();
    let saved = app.bot(req.id).await.unwrap();
    assert_eq!(saved.configuration.model.as_deref(), Some("fixture/b"));
    assert_eq!(saved.session.child_model.as_deref(), Some("fixture/a"));
    assert_eq!(
        app.model_defaults().await.unwrap().child_model.as_deref(),
        Some("fixture/b")
    );
    let source = ChildSource {
        scope,
        item: ItemId::new(),
    };
    app.send(
        scope.branch_id,
        source.item,
        Input::user("root source"),
        InputMode::Followup,
    )
    .await
    .unwrap();
    tree_started(&second, 1).await;
    let child = app
        .create_child(ChildRequest {
            source,
            child: SessionId::new(),
            input_item: ItemId::new(),
            name: "Reviewer".into(),
            input: Input::user("inherited child"),
            workspace: None,
        })
        .await
        .unwrap()
        .scope
        .session_id;
    tree_started(&first, 1).await;
    let running = app.read_session(child).await.unwrap();
    assert!(matches!(
        app.set_model(child, "fixture/b".into(), running.session.revision)
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    app.stop(req.id).await.unwrap();
    let idle = app.read_session(child).await.unwrap();
    app.set_model(child, "fixture/b".into(), idle.session.revision)
        .await
        .unwrap();
    assert_eq!(
        app.read_session(child)
            .await
            .unwrap()
            .session
            .config
            .model
            .as_str(),
        "fixture/b"
    );
    let parent = app.bot(req.id).await.unwrap();
    assert_eq!(parent.session.queued, 1);
    assert_eq!(parent.session.child_model.as_deref(), Some("fixture/a"));
    app.set_child_model(req.id, None, parent.session.session.revision)
        .await
        .unwrap();
    let parent = app.bot(req.id).await.unwrap();
    assert_eq!(parent.session.child_model, None);
    assert_eq!(parent.session.queued, 1);
    let mut edit = parent.configuration;
    edit.model = None;
    edit.enabled = true;
    let updated = app
        .update_bot(req.id, edit, parent.session.session.revision)
        .await
        .unwrap();
    assert_eq!(updated.session.session.config.model.as_str(), "fixture/a");
    tree_drained(&app, req.id).await;
    app.set_default_model("fixture/b".into()).await.unwrap();
    app.send(
        scope.branch_id,
        ItemId::new(),
        Input::user("queued at root"),
        InputMode::Followup,
    )
    .await
    .unwrap();
    tree_drained(&app, req.id).await;
    assert_eq!(second.resumed.load(Ordering::SeqCst), 1);
    assert_eq!(app.bot(req.id).await.unwrap().configuration.model, None);
    app.shutdown().await.unwrap();
}
