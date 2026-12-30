use crate::{runtime::dispatch::RuntimeModel, storage::Store, App, AppConfig, Harness, Models};
use ash_core::AshError;
use std::sync::Arc;

impl App {
    /// Load configuration and start the native Item host in its data directory.
    /// The caller must authenticate operator access before exposing host capabilities remotely.
    pub async fn load(config: AppConfig) -> Result<Self, AshError> {
        Self::load_with_harness(config, Harness::default()).await
    }

    /// Load configured models with process-local tool capabilities.
    pub async fn load_with_harness(config: AppConfig, harness: Harness) -> Result<Self, AshError> {
        let models = load_models(&config, false).await?;
        Self::open_with_harness(config, models, harness).await
    }

    /// Bootstrap a settings-capable host. Only the data directory owner may create model.yaml.
    pub async fn load_or_initialize(config: AppConfig, harness: Harness) -> Result<Self, AshError> {
        let store = Store::open_item(config.data_dir.clone()).await?;
        let models = load_models(&config, true).await?;
        Self::from_store(store, config, models, harness).await
    }

    /// Start the native Item host with caller-provided model capabilities.
    pub async fn open(config: AppConfig, models: Arc<Models>) -> Result<Self, AshError> {
        Self::open_with_harness(config, models, Harness::default()).await
    }

    /// Inject process-local capabilities for ordinary Item sessions.
    pub async fn open_with_harness(
        config: AppConfig,
        models: Arc<Models>,
        harness: Harness,
    ) -> Result<Self, AshError> {
        let store = Store::open_item(config.data_dir.clone()).await?;
        Self::from_store(store, config, models, harness).await
    }

    async fn from_store(
        store: Store,
        config: AppConfig,
        models: Arc<Models>,
        mut harness: Harness,
    ) -> Result<Self, AshError> {
        let catalog = Self::select_model(&store, &config, models).await?;
        let route: Arc<str> = catalog.selected.as_str().into();
        harness.initialize(&store, &config, route.clone()).await?;
        let model = RuntimeModel {
            route,
            #[cfg(any(test, feature = "session-test-fixture"))]
            injected: None,
        };
        Ok(Self::start(store, config, catalog, harness, model))
    }
}

async fn load_models(config: &AppConfig, initialize: bool) -> Result<Arc<Models>, AshError> {
    let options = config.clone();
    tokio::task::spawn_blocking(move || {
        if initialize {
            crate::models::initialize_config(&options.data_dir)?;
        }
        Models::load(&options)
    })
    .await
    .map_err(|error| AshError::Config(error.into()))?
    .map_err(|error| AshError::Config(error.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::database::{verify_layout, DatabaseError, LockedDirectory};
    use crate::{BotConfiguration, BotProfile, CreateBot};
    use ash_core::ModelClient;
    use ash_core::{ModelRequest, ModelStream, ProtocolError, SessionId};
    use rusqlite::{Connection, OpenFlags};
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    struct UnusedModel;

    impl ModelClient for UnusedModel {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            panic!("startup and project creation must not contact a model");
        }
    }

    fn fixture_parent() -> tempfile::TempDir {
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        fs::create_dir_all(&target).unwrap();
        tempfile::tempdir_in(target).unwrap()
    }

    async fn start(path: PathBuf) -> Result<App, AshError> {
        App::open(
            AppConfig {
                data_dir: path,
                ..Default::default()
            },
            item_fixture_models(),
        )
        .await
    }

    fn item_fixture_models() -> Arc<Models> {
        Arc::new(
            Models::from_config(
                serde_json::from_value(serde_json::json!({
                    "providers":{"fixture":{"models":{"text":{"protocol":"openai"}}}}
                }))
                .unwrap(),
            )
            .unwrap()
            .with_client("fixture/text", Arc::new(UnusedModel))
            .unwrap(),
        )
    }

    #[tokio::test]
    async fn initialization_cannot_write_to_another_hosts_data_directory() {
        let dir = tempfile::tempdir().unwrap();
        let _lock = LockedDirectory::acquire(dir.path()).unwrap();
        let config = AppConfig {
            data_dir: dir.path().into(),
            ..Default::default()
        };
        assert!(App::load_or_initialize(config, Harness::default())
            .await
            .is_err());
        assert!(!dir.path().join("model.yaml").exists());
    }

    #[tokio::test]
    async fn item_host_creates_relative_data_directory_and_reopens_under_the_same_lock() {
        let cwd = std::env::current_dir().unwrap();
        let sandbox = tempfile::tempdir_in(&cwd).unwrap();
        let path = sandbox.path().join("new/data");
        let config = AppConfig {
            data_dir: path.strip_prefix(&cwd).unwrap().to_owned(),
            model: Some("fixture/text".into()),
            ..Default::default()
        };
        let app = App::open(config.clone(), item_fixture_models())
            .await
            .unwrap();
        let project = app
            .create_project(sandbox.path().to_owned(), None)
            .await
            .unwrap();
        let session = SessionId::new();
        let scope = app.create_session(session, project.id, None).await.unwrap();
        assert_eq!(
            app.read_session(session)
                .await
                .unwrap()
                .session
                .selected_branch_id,
            scope.branch_id
        );
        assert!(matches!(
            LockedDirectory::acquire(&path),
            Err(DatabaseError::InUse)
        ));
        app.shutdown().await.unwrap();
        let db =
            Connection::open_with_flags(path.join("ash.sqlite3"), OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        verify_layout(&db).unwrap();
        drop(db);
        fs::write(
            path.join("model.yaml"),
            "providers:\n  fixture:\n    models:\n      text:\n        protocol: openai\n",
        )
        .unwrap();
        let reopened = App::load(config).await.unwrap();
        let opening = reopened.watch_session(scope).await.unwrap();
        assert!(opening.snapshot().baseline.queue.entries.is_empty());
        reopened.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn item_host_upgrades_existing_projects_before_loading_the_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ash.sqlite3");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(include_str!("storage/migrations/054.sql"))
            .unwrap();
        db.pragma_update(None, "user_version", 54).unwrap();
        let project = ash_core::ProjectId::new();
        db.execute(
            "INSERT INTO projects(id,directory) VALUES(?1,?2)",
            rusqlite::params![project.to_string(), dir.path().to_str().unwrap()],
        )
        .unwrap();
        drop(db);

        let app = start(dir.path().to_owned()).await.unwrap();
        assert_eq!(
            app.listed_project(project).await.unwrap().directory,
            dir.path()
        );
        app.shutdown().await.unwrap();
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        verify_layout(&db).unwrap();
    }

    #[tokio::test]
    async fn refuses_incompatible_databases_before_recovery_without_rewriting_them() {
        use crate::storage::database::migrations::BASE;
        for version in [0, 13, BASE - 1, crate::SCHEMA_VERSION + 1]
            .into_iter()
            .chain(BASE..=crate::SCHEMA_VERSION)
        {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("ash.sqlite3");
            let db = Connection::open(&path).unwrap();
            crate::storage::database::initialize(&db).unwrap();
            db.pragma_update(None, "user_version", version).unwrap();
            if (BASE..=crate::SCHEMA_VERSION).contains(&version) {
                db.execute("DROP TRIGGER sessions_no_reuse", []).unwrap();
            }
            drop(db);
            let before = fs::read(&path).unwrap();
            let error = start(dir.path().to_owned()).await.err().unwrap();
            let reason = match version {
                0 => "unversioned".to_owned(),
                BASE..=crate::SCHEMA_VERSION => "layout".to_owned(),
                _ => format!("unsupported database schema {version}"),
            };
            assert!(error.to_string().contains(&reason), "{error}");
            assert_eq!(fs::read(&path).unwrap(), before);
            assert!(!dir.path().join("ash.sqlite3-wal").exists());
        }
    }

    #[tokio::test]
    async fn item_host_runs_a_due_bot_script_and_records_its_output() {
        use crate::{ScheduleAction, ScheduleConfig, ScheduleRunStatus, ScheduleTrigger};
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let app = App::open(
            AppConfig {
                data_dir: dir.path().to_owned(),
                ..Default::default()
            },
            item_fixture_models(),
        )
        .await
        .unwrap();
        let bot = SessionId::new();
        app.create_bot(CreateBot {
            id: bot,
            config: BotConfiguration {
                name: "test timer".into(),
                model: None,
                profile: BotProfile::builtin().unwrap(),
                allowed_projects: vec![],
                enabled: true,
            },
        })
        .await
        .unwrap();
        let mut schedules = Vec::new();
        // One more than the four available script slots.
        for n in 0..5 {
            let schedule = app
                .create_bot_schedule(
                    bot,
                    ScheduleConfig {
                        name: format!("test script {n}"),
                        enabled: true,
                        trigger: ScheduleTrigger::Interval { seconds: 3600 },
                        action: ScheduleAction::Code {
                            code: r#"text((await tools.exec_command({cmd: "sleep 0.1; printf 'fixture output'"})).output)"#.into(),
                            timeout_seconds: 5,
                        },
                    },
                )
                .await
                .unwrap();
            schedules.push(schedule.id);
        }
        let due = crate::schedules::now_ms() - 10;
        app.store
            .call(move |c| {
                c.execute(
                    "UPDATE bot_schedules SET next_at=?1 WHERE bot_id=?2",
                    rusqlite::params![due, bot.to_string()],
                )
                .map_err(crate::storage::db)?;
                Ok(())
            })
            .await
            .unwrap();
        app.store.input_changes.schedules.notify_one();
        for schedule_id in schedules {
            let summary = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let runs = app
                        .bot_schedule_runs(bot, schedule_id, None)
                        .await
                        .unwrap()
                        .runs;
                    if let Some(run) = runs.into_iter().find(|run| run.finished_at.is_some()) {
                        break run;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .unwrap();
            let run = app
                .bot_schedule_run(bot, schedule_id, summary.scheduled_at)
                .await
                .unwrap();
            assert_eq!(summary.scheduled_at, due);
            assert_eq!(summary.data.status, ScheduleRunStatus::Succeeded);
            assert_eq!(summary.data.delivered, None);
            assert_eq!(run.stdout, "fixture output");
            assert_eq!(
                app.bot_schedule_runs(bot, schedule_id, None)
                    .await
                    .unwrap()
                    .runs
                    .len(),
                1
            );
        }
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn switched_model_is_published_and_used_for_the_next_execution() {
        use crate::session_publication::{CatalogEvent, Delivery, Event, ExecutionResult};
        use ash_core::{AppError, Input, InputMode, ItemId, ModelEvent, StopReason};
        use std::time::Duration;

        struct Reply(&'static str, Option<Arc<tokio::sync::Notify>>);
        impl ModelClient for Reply {
            fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
                assert_eq!(request.model.as_str(), self.0);
                assert!(request
                    .context
                    .context_updates()
                    .iter()
                    .all(|record| !record.text.contains("Private fixture instructions")));
                let response = self.0;
                let gate = self.1.clone();
                Ok(Box::pin(
                    futures::stream::once(async move {
                        if let Some(gate) = gate {
                            gate.notified().await;
                        }
                        Ok(ModelEvent::Text(response.into()))
                    })
                    .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                        StopReason::EndTurn,
                    ))])),
                ))
            }
        }
        use futures::StreamExt;

        let parent = fixture_parent();
        let workspace = parent.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        fs::write(workspace.join("AGENTS.md"), "Private fixture instructions").unwrap();
        let gate = Arc::new(tokio::sync::Notify::new());
        let models = Arc::new(Models::from_config(serde_json::from_value(serde_json::json!({
            "providers": {"fixture": {"models": {"old": {"protocol": "openai"}, "new": {"protocol": "openai"}}}}
        })).unwrap()).unwrap()
            .with_client("fixture/old", Arc::new(Reply("old", None))).unwrap()
            .with_client("fixture/new", Arc::new(Reply("new", Some(gate.clone())))).unwrap());
        let app = App::open_with_harness(
            AppConfig {
                data_dir: parent.path().join("data"),
                model: Some("fixture/old".into()),
                ..Default::default()
            },
            models,
            Harness::new(),
        )
        .await
        .unwrap();
        let text = &app;
        let project = text.create_project(workspace, None).await.unwrap();
        let id = SessionId::new();
        let scope = text.create_session(id, project.id, None).await.unwrap();
        text.send(
            scope.branch_id,
            ItemId::new(),
            Input::user("before"),
            InputMode::Followup,
        )
        .await
        .unwrap();
        let timeout = Duration::from_secs(5);
        tokio::time::timeout(timeout, app.drain(id))
            .await
            .unwrap()
            .unwrap();
        let before = text.read_session(id).await.unwrap();
        assert_eq!(before.last_result, Some(ExecutionResult::Done));
        assert_eq!(text.list_models().await.unwrap().choices.len(), 2);
        let mut watch = text
            .watch_session(scope)
            .await
            .unwrap()
            .start_after_snapshot();
        let mut catalog = text.open_catalog().await.unwrap().start_after_snapshot();
        app.set_model(id, "fixture/new".into(), before.session.revision)
            .await
            .unwrap();
        let Some(Delivery::Batch(batch)) =
            tokio::time::timeout(timeout, watch.recv()).await.unwrap()
        else {
            panic!("watch closed")
        };
        assert!(batch
            .events
            .iter()
            .any(|event| matches!(event, Event::SessionUpdated(summary)
            if summary.session.config.model.as_str() == "fixture/new")));
        let Some(Delivery::Batch(batch)) =
            tokio::time::timeout(timeout, catalog.recv()).await.unwrap()
        else {
            panic!("catalog closed")
        };
        assert!(batch.events.iter().any(|event| matches!(event, CatalogEvent::SessionsUpdated { sessions, .. }
            if sessions.iter().any(|summary| summary.session.id == id && summary.session.config.model.as_str() == "fixture/new"))));
        assert!(matches!(
            app.set_model(id, "fixture/old".into(), before.session.revision)
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        text.send(
            scope.branch_id,
            ItemId::new(),
            Input::user("after"),
            InputMode::Followup,
        )
        .await
        .unwrap();
        let busy = text.read_session(id).await.unwrap();
        assert!(matches!(
            app.set_model(id, "fixture/old".into(), busy.session.revision)
                .await,
            Err(AshError::App(AppError::Busy | AppError::Conflict))
        ));
        gate.notify_one();
        tokio::time::timeout(timeout, app.drain(id))
            .await
            .unwrap()
            .unwrap();
        let snapshot = text.watch_session(scope).await.unwrap();
        let baseline = &snapshot.snapshot().baseline;
        assert_eq!(baseline.last_result, Some(ExecutionResult::Done));
        let page = text
            .history(
                scope,
                crate::session::HistoryRead {
                    cut: crate::session::HistoryCut::Fixed(baseline.history_head),
                    direction: crate::session::HistoryDirection::Recent,
                    limit: 16,
                },
            )
            .await
            .unwrap();
        assert_eq!(page.items.len(), 4);
        let crate::session::HistoryItem::Message(message) = &page.items[3] else {
            panic!("missing reply")
        };
        assert!(
            matches!(&message.item.content[0], crate::MessageContentView::Text { text, .. } if text == "new")
        );
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_open_has_one_writer_and_preserves_committed_data() {
        let parent = fixture_parent();
        let data = parent.path().join("data");
        let workspace = parent.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let (first, second) = tokio::join!(start(data.clone()), start(data.clone()));
        let app = match (first, second) {
            (Ok(app), Err(_)) | (Err(_), Ok(app)) => app,
            _ => panic!("exactly one writer must acquire the directory"),
        };
        assert!(app
            .store
            .call(|c| {
                c.pragma_query_value(None, "foreign_keys", |row| row.get::<_, bool>(0))
                    .map_err(crate::storage::db)
            })
            .await
            .unwrap());
        let project = app
            .create_project(workspace, Some("Project".into()))
            .await
            .unwrap();
        let bot_id = SessionId::new();
        let bot = app
            .create_bot(CreateBot {
                id: bot_id,
                config: BotConfiguration {
                    name: "Persistent bot".into(),
                    model: None,
                    profile: BotProfile::builtin().unwrap(),
                    allowed_projects: vec![project.id],
                    enabled: true,
                },
            })
            .await
            .unwrap();
        let expected_bot_directory = data
            .canonicalize()
            .unwrap()
            .join("bots")
            .join(bot_id.to_string())
            .join("workspace");
        assert_eq!(bot.workspace.directory, expected_bot_directory);
        assert!(expected_bot_directory.is_dir());
        assert_eq!(
            app.bot(bot_id).await.unwrap().configuration.name,
            "Persistent bot"
        );
        app.shutdown().await.unwrap();

        let database = data.join("ash.sqlite3");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(data.metadata().unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(
                database.metadata().unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let persisted =
            Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let name: String = persisted
            .query_row(
                "SELECT name FROM projects WHERE id=?1",
                [project.id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(name, "Project");
        verify_layout(&persisted).unwrap();
        drop(persisted);
        let resumed = start(data.clone()).await.unwrap();
        assert!(
            start(data).await.is_err(),
            "a second writer cannot resume the same directory"
        );
        assert_eq!(
            resumed.bot(bot_id).await.unwrap().configuration.name,
            "Persistent bot"
        );
        resumed.shutdown().await.unwrap();
    }
}
