use super::{root, send, Collaborative};
use crate::{App, AppConfig, BotConfiguration, CreateBot, ModelDefaults, Models, Scope};
use ash_core::{
    AppError, AshError, ItemBody, ItemId, ModelClient, ModelEvent, ModelRequest, ModelStream,
    ProtocolError, SessionId, StopReason,
};
use futures::StreamExt;
use serde_json::json;
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
};
use tokio::sync::Notify;

fn config(path: &Path) -> AppConfig {
    AppConfig {
        data_dir: path.into(),
        ..Default::default()
    }
}

fn catalog(client: Arc<dyn ModelClient>) -> Arc<Models> {
    let mut models = Models::from_config(
        serde_json::from_value(json!({
            "providers": {"p": {"api_key": "fixture", "models": {
                "a": {"protocol": "openai", "context_window": 200000},
                "b": {"protocol": "openai", "context_window": 200000},
                "child": {"protocol": "openai", "context_window": 200000}
            }}}
        }))
        .unwrap(),
    )
    .unwrap();
    for model in ["p/a", "p/b", "p/child"] {
        models = models.with_client(model, client.clone()).unwrap();
    }
    Arc::new(models)
}

#[derive(Default)]
struct Capture {
    requests: Mutex<Vec<(SessionId, String)>>,
    hold: AtomicBool,
    started: Notify,
    release: Arc<Notify>,
}
impl ModelClient for Capture {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.requests
            .lock()
            .unwrap()
            .push((request.session_id.unwrap(), request.model.as_str().into()));
        let input_tokens = ash_core::estimate_request_tokens(request.view()) as u64;
        let hold = self.hold.swap(false, Ordering::SeqCst);
        let release = self.release.clone();
        self.started.notify_one();
        Ok(Box::pin(
            futures::stream::once(async move {
                if hold {
                    release.notified().await;
                }
                Ok(ModelEvent::Text("answer".into()))
            })
            .chain(futures::stream::iter([
                Ok(ModelEvent::Usage(ash_core::ModelUsage {
                    input_tokens: Some(input_tokens),
                    output_tokens: Some(2),
                    complete: true,
                    ..Default::default()
                })),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])),
        ))
    }
}

#[tokio::test]
async fn defaults_reopen_clear_and_validate_without_project_broadcasts() {
    let dir = tempfile::tempdir().unwrap();
    let models = catalog(Arc::new(Capture::default()));
    let app = App::open(config(dir.path()), models.clone()).await.unwrap();
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), Scope::Projects).await.unwrap();
    app.set_default_model("p/b".into()).await.unwrap();
    app.set_child_default_model(Some("p/child".into()))
        .await
        .unwrap();
    let expected = ModelDefaults {
        model: "p/b".into(),
        child_model: Some("p/child".into()),
    };
    assert_eq!(app.model_defaults().await.unwrap(), expected);
    assert!(app
        .set_child_default_model(Some("p/missing".into()))
        .await
        .is_err());
    assert!(app.set_default_model("p/missing".into()).await.is_err());
    assert_eq!(app.model_defaults().await.unwrap(), expected);
    assert!(observer.receiver.try_recv().is_err());
    app.shutdown().await.unwrap();
    let app = App::open(config(dir.path()), models.clone()).await.unwrap();
    assert_eq!(app.model_defaults().await.unwrap(), expected);
    app.set_child_default_model(None).await.unwrap();
    app.shutdown().await.unwrap();
    let app = App::open(config(dir.path()), models).await.unwrap();
    assert_eq!(
        app.model_defaults().await.unwrap(),
        ModelDefaults {
            model: "p/b".into(),
            child_model: None
        }
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn saving_catalog_never_overwrites_the_preferred_model_with_a_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path());
    let app = App::open(config.clone(), catalog(Arc::new(Capture::default())))
        .await
        .unwrap();
    app.set_default_model("p/b".into()).await.unwrap();
    let db = rusqlite::Connection::open(dir.path().join("ash.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_model_preference BEFORE INSERT ON preferences
         WHEN NEW.key = 'model' BEGIN
             SELECT RAISE(ABORT, 'catalog save must not write the model preference');
         END;",
    )
    .unwrap();
    let replacement = serde_json::from_value(json!({
        "providers": {"p": {"models": {"new": {"protocol": "openai"}}}}
    }))
    .unwrap();
    app.save_model_configuration(replacement).await.unwrap();
    let on_disk = app.model_configuration().await.unwrap();
    assert!(on_disk.providers["p"].models.contains_key("new"));
    assert!(!on_disk.providers["p"].models.contains_key("b"));

    let live = app.models(None).await.unwrap();
    assert_eq!(live.current, "p/new");
    assert!(live.choices.iter().any(|choice| choice.id == live.current));
    let saved: String = db
        .query_row(
            "SELECT value FROM preferences WHERE key = 'model'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(saved, "p/b");
    db.execute_batch("DROP TRIGGER reject_model_preference;")
        .unwrap();
    drop(db);

    app.shutdown().await.unwrap();
    let app = App::load(config).await.unwrap();
    assert_eq!(app.model_defaults().await.unwrap().model, "p/new");

    let restored = serde_json::from_value(json!({
        "providers": {"p": {"models": {
            "a": {"protocol": "openai"},
            "b": {"protocol": "openai"}
        }}}
    }))
    .unwrap();
    app.save_model_configuration(restored).await.unwrap();
    assert_eq!(app.model_defaults().await.unwrap().model, "p/b");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn rejecting_a_catalog_keeps_the_saved_and_live_models() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model.yaml");
    let original = "providers: {p: {models: {a: {protocol: openai}}}}\n";
    std::fs::write(&path, original).unwrap();
    let app = App::load(config(dir.path())).await.unwrap();

    let invalid = serde_json::from_value(json!({"providers": {}})).unwrap();
    assert!(matches!(
        app.save_model_configuration(invalid).await,
        Err(AshError::Config(_))
    ));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    assert_eq!(app.model_defaults().await.unwrap().model, "p/a");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn child_default_is_independent_of_parent_and_does_not_rewrite_existing_children() {
    for child_default in [None, Some("p/child")] {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Collaborative {
            parent: Mutex::new(None),
            calls: AtomicUsize::new(0),
        });
        let app = App::open(config(dir.path()), catalog(fake)).await.unwrap();
        let parent = root(&app, dir.path()).await;
        app.set_default_model("p/b".into()).await.unwrap();
        app.set_child_default_model(Some("p/child".into()))
            .await
            .unwrap();
        app.set_child_default_model(child_default.map(String::from))
            .await
            .unwrap();
        send(&app, parent, ItemId::new(), "collaborate".into(), None)
            .await
            .unwrap();
        app.drain(parent).await.unwrap();
        let children = app
            .sessions(None, Some(parent))
            .await
            .unwrap()
            .into_iter()
            .filter(|view| view.session.parent_id == Some(parent))
            .collect::<Vec<_>>();
        assert_eq!(children.len(), 2);
        let expected = child_default.unwrap_or("p/b");
        assert!(children
            .iter()
            .all(|view| view.session.config.model.as_str() == expected));
        assert_eq!(
            app.session(parent)
                .await
                .unwrap()
                .session
                .config
                .model
                .as_str(),
            "p/a"
        );
        app.set_default_model("p/child".into()).await.unwrap();
        app.set_child_default_model(None).await.unwrap();
        let revision = app.session(parent).await.unwrap().session.revision;
        app.set_model(parent, "p/b".into(), revision).await.unwrap();
        for child in children {
            assert_eq!(
                app.session(child.session.id)
                    .await
                    .unwrap()
                    .session
                    .config
                    .model
                    .as_str(),
                expected
            );
        }
        app.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn removed_child_default_falls_back_for_new_children_without_rewriting_the_preference() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Collaborative {
        parent: Mutex::new(None),
        calls: AtomicUsize::new(0),
    });
    let app = App::open(config(dir.path()), catalog(fake.clone()))
        .await
        .unwrap();
    app.set_child_default_model(Some("p/child".into()))
        .await
        .unwrap();
    app.set_default_model("p/b".into()).await.unwrap();
    let parent = root(&app, dir.path()).await;
    app.shutdown().await.unwrap();
    let models = Models::from_config(serde_json::from_value(json!({"providers":{"p":{"api_key":"fixture","models":{"a":{"protocol":"openai","context_window":200000},"b":{"protocol":"openai","context_window":200000}}}}})).unwrap()).unwrap().with_client("p/a", fake.clone()).unwrap().with_client("p/b", fake).unwrap();
    let app = App::open(config(dir.path()), Arc::new(models))
        .await
        .unwrap();
    let revision = app.session(parent).await.unwrap().session.revision;
    app.set_model(parent, "p/a".into(), revision).await.unwrap();
    send(&app, parent, ItemId::new(), "collaborate".into(), None)
        .await
        .unwrap();
    app.drain(parent).await.unwrap();
    let children = app
        .sessions(None, Some(parent))
        .await
        .unwrap()
        .into_iter()
        .filter(|view| view.session.parent_id == Some(parent))
        .collect::<Vec<_>>();
    assert_eq!(children.len(), 2);
    assert!(children
        .iter()
        .all(|view| view.session.config.model.as_str() == "p/b"));
    assert_eq!(
        app.model_defaults().await.unwrap().child_model.as_deref(),
        Some("p/child")
    );
    app.shutdown().await.unwrap();
}

async fn bot(app: &App, path: &Path, model: Option<&str>) -> SessionId {
    let _ = path;
    let id = SessionId::new();
    app.create_bot(CreateBot {
        id,
        config: BotConfiguration {
            name: "fixture".into(),
            profile: crate::BotProfile::builtin().unwrap(),
            allowed_projects: vec![],
            model: model.map(String::from),
            enabled: true,
        },
    })
    .await
    .unwrap();
    id
}

async fn turn(app: &App, id: SessionId) {
    send(app, id, ItemId::new(), "hello".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
}

fn floor(path: &Path, id: SessionId) -> Option<ash_core::ProviderBoundary> {
    rusqlite::Connection::open(path.join("ash.sqlite3"))
        .unwrap()
        .query_row(
            "SELECT provider_floor FROM branches WHERE session_id=?1",
            [id.to_string()],
            |row| row.get::<_, Option<String>>(0),
        )
        .unwrap()
        .map(|json| serde_json::from_str(&json).unwrap())
}

#[tokio::test]
async fn bots_follow_next_execution_pin_session_choices_and_preserve_override_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let capture = Arc::new(Capture::default());
    let models = catalog(capture.clone());
    let app = App::open(config(dir.path()), models.clone()).await.unwrap();
    let following = bot(&app, dir.path(), None).await;
    let pinned = bot(&app, dir.path(), Some("p/a")).await;
    let ordinary = root(&app, dir.path()).await;
    app.set_child_default_model(Some("p/child".into()))
        .await
        .unwrap();
    turn(&app, following).await;
    let previous_turn = app
        .export_history(following)
        .await
        .unwrap()
        .last()
        .unwrap()
        .0
        .id;
    app.set_default_model("p/b".into()).await.unwrap();
    assert_eq!(
        app.bot(following)
            .await
            .unwrap()
            .session
            .session
            .config
            .model
            .as_str(),
        "p/a"
    );
    assert_eq!(app.bot(following).await.unwrap().configuration.model, None);
    turn(&app, following).await;
    turn(&app, pinned).await;
    assert_eq!(
        capture.requests.lock().unwrap().as_slice(),
        [
            (following, "a".into()),
            (following, "b".into()),
            (pinned, "a".into())
        ]
    );
    assert_eq!(
        floor(dir.path(), following),
        Some(ash_core::ProviderBoundary::ThroughTurn {
            turn_id: previous_turn
        }),
        "the old response cannot supply a continuation after the default changes"
    );
    assert_eq!(
        app.session(ordinary)
            .await
            .unwrap()
            .session
            .config
            .model
            .as_str(),
        "p/a"
    );
    let revision = app.session(following).await.unwrap().session.revision;
    app.set_model(following, "p/a".into(), revision)
        .await
        .unwrap();
    assert_eq!(
        app.bot(following)
            .await
            .unwrap()
            .configuration
            .model
            .as_deref(),
        Some("p/a")
    );
    assert!(matches!(
        app.set_model(following, "p/child".into(), revision).await,
        Err(AshError::App(AppError::Conflict))
    ));
    turn(&app, following).await;
    assert_eq!(
        app.bot(following)
            .await
            .unwrap()
            .session
            .session
            .config
            .model
            .as_str(),
        "p/a"
    );
    assert_eq!(app.model_defaults().await.unwrap().model, "p/b");
    app.shutdown().await.unwrap();
    let app = App::open(config(dir.path()), models).await.unwrap();
    assert_eq!(
        app.bot(following)
            .await
            .unwrap()
            .configuration
            .model
            .as_deref(),
        Some("p/a")
    );
    assert_eq!(
        app.bot(pinned)
            .await
            .unwrap()
            .configuration
            .model
            .as_deref(),
        Some("p/a")
    );
    app.set_bot_enabled(following, true).await.unwrap();
    let view = app.bot(following).await.unwrap();
    app.update_bot(
        following,
        BotConfiguration {
            name: "follow again".into(),
            profile: crate::BotProfile::builtin().unwrap(),
            allowed_projects: vec![],
            model: None,
            enabled: true,
        },
        view.session.session.revision,
    )
    .await
    .unwrap();
    assert_eq!(app.bot(following).await.unwrap().configuration.model, None);
    turn(&app, following).await;
    assert_eq!(
        capture.requests.lock().unwrap().last().unwrap(),
        &(following, "b".into())
    );
    let view = app.bot(following).await.unwrap();
    assert!(app
        .update_bot(
            following,
            BotConfiguration {
                name: "invalid".into(),
                profile: crate::BotProfile::builtin().unwrap(),
                allowed_projects: vec![],
                model: Some("p/missing".into()),
                enabled: true
            },
            view.session.session.revision
        )
        .await
        .is_err());
    assert_eq!(app.bot(following).await.unwrap().configuration.model, None);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn active_bot_keeps_its_model_until_the_next_execution() {
    let dir = tempfile::tempdir().unwrap();
    let capture = Arc::new(Capture::default());
    capture.hold.store(true, Ordering::SeqCst);
    let app = App::open(config(dir.path()), catalog(capture.clone()))
        .await
        .unwrap();
    let id = bot(&app, dir.path(), None).await;
    send(&app, id, ItemId::new(), "hold".into(), None)
        .await
        .unwrap();
    capture.started.notified().await;
    let active = app.session(id).await.unwrap().active_turn_id;
    assert!(active.is_some());
    app.set_default_model("p/b".into()).await.unwrap();
    let view = app.bot(id).await.unwrap();
    assert_eq!(view.session.active_turn_id, active);
    assert_eq!(view.session.session.config.model.as_str(), "p/a");
    assert!(matches!(
        app.set_model(id, "p/b".into(), view.session.session.revision)
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    assert_eq!(app.bot(id).await.unwrap().configuration.model, None);
    capture.release.notify_one();
    app.drain(id).await.unwrap();
    turn(&app, id).await;
    assert_eq!(
        capture.requests.lock().unwrap().as_slice(),
        [(id, "a".into()), (id, "b".into())]
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_manual_compaction_resolves_the_current_default_without_pinning_it() {
    let dir = tempfile::tempdir().unwrap();
    let capture = Arc::new(Capture::default());
    let app = App::open(config(dir.path()), catalog(capture.clone()))
        .await
        .unwrap();
    let id = bot(&app, dir.path(), None).await;
    send(&app, id, ItemId::new(), "input ".repeat(6000).into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    let previous_turn = app.export_history(id).await.unwrap().last().unwrap().0.id;
    app.set_default_model("p/b".into()).await.unwrap();
    let revision = app.session(id).await.unwrap().session.revision;
    app.compact(id, revision).await.unwrap();
    assert_eq!(
        capture.requests.lock().unwrap().as_slice(),
        [(id, "a".into()), (id, "b".into())]
    );
    let view = app.bot(id).await.unwrap();
    assert_eq!(view.configuration.model, None);
    assert_eq!(view.session.session.config.model.as_str(), "p/b");
    assert_eq!(
        floor(dir.path(), id),
        Some(ash_core::ProviderBoundary::ThroughTurn {
            turn_id: previous_turn
        })
    );
    let history = app.export_history(id).await.unwrap();
    assert!(history.last().unwrap().1.iter().any(|item| matches!(
        &item.body,
        ItemBody::Summary {
            progress: ash_core::ItemSummary::Finished { .. }
        }
    )));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn removed_bot_override_falls_back_without_becoming_follow_mode() {
    let dir = tempfile::tempdir().unwrap();
    let capture = Arc::new(Capture::default());
    let app = App::open(config(dir.path()), catalog(capture.clone()))
        .await
        .unwrap();
    let id = bot(&app, dir.path(), Some("p/b")).await;
    turn(&app, id).await;
    let previous_turn = app.export_history(id).await.unwrap().last().unwrap().0.id;
    let revision = app.session(id).await.unwrap().session.revision;
    let models = Models::from_config(serde_json::from_value(json!({"providers":{"p":{"api_key":"fixture","models":{"a":{"protocol":"openai","context_window":200000}}}}})).unwrap()).unwrap().with_client("p/a", capture.clone()).unwrap();
    app.shutdown().await.unwrap();
    let app = App::open(config(dir.path()), Arc::new(models))
        .await
        .unwrap();
    app.set_bot_enabled(id, true).await.unwrap();
    turn(&app, id).await;
    let view = app.bot(id).await.unwrap();
    assert_eq!(view.configuration.model.as_deref(), Some("p/b"));
    assert_eq!(view.session.session.config.model.as_str(), "p/a");
    assert!(view.session.session.revision > revision);
    assert_eq!(
        floor(dir.path(), id),
        Some(ash_core::ProviderBoundary::ThroughTurn {
            turn_id: previous_turn
        })
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_publication_resolves_the_latest_committed_preference() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::open(config(dir.path()), catalog(Arc::new(Capture::default())))
        .await
        .unwrap();
    let replacement = Models::from_config(
        serde_json::from_value(json!({
            "providers": {"p": {"api_key": "fixture", "models": {
                "a": {"protocol": "openai"}, "b": {"protocol": "openai"}
            }}}
        }))
        .unwrap(),
    )
    .unwrap();
    app.set_default_model("p/b".into()).await.unwrap();
    let shared = Arc::new(parking_lot::RwLock::new(crate::models::Catalog {
        models: catalog(Arc::new(Capture::default())),
        selected: "p/a".into(),
    }));
    app.store
        .publish_models(shared.clone(), replacement)
        .await
        .unwrap();
    assert_eq!(shared.read().selected, "p/b");
    assert!(shared.read().models.context_window("p/child").is_err());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_cancels_runtime_before_waiting_for_model_save() {
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(
        App::open(config(dir.path()), catalog(Arc::new(Capture::default())))
            .await
            .unwrap(),
    );
    let gate = app.store.model_save.lock().await;
    let task = {
        let app = app.clone();
        tokio::spawn(async move { app.shutdown().await })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !app.store.control.read().shutdown {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!task.is_finished());
    drop(gate);
    task.await.unwrap().unwrap();
}
