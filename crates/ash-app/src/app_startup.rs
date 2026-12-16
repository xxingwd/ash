use crate::{
    runtime::dispatch::RuntimeModel, storage::Store, App, AppConfig, Harness, HostTools, Models,
};
use ash_core::{AshError, ModelClient};
use std::{path::PathBuf, sync::Arc};

impl App {
    /// Open a configuration-backed flat host. The caller is responsible for
    /// exposing its operator capabilities only to authenticated operators.
    pub async fn start_flat_host(config: AppConfig, resume: bool) -> Result<Self, AshError> {
        let models = load_models(&config).await?;
        let store = Store::open_flat_configured(config.data_dir.clone(), resume).await?;
        Self::start_configured_item(store, config, models, Harness::default(), None).await
    }

    /// Load configuration and start the native Item host in its data directory.
    /// The caller must authenticate operator access before exposing host capabilities remotely.
    pub async fn load(config: AppConfig) -> Result<Self, AshError> {
        let models = load_models(&config).await?;
        Self::open(config, models).await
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
        let bash = crate::schedules::bash_path()?;
        let store = Store::open_item(config.data_dir.clone()).await?;
        Self::start_configured_item(store, config, models, harness, Some(bash)).await
    }

    async fn start_configured_item(
        store: Store,
        config: AppConfig,
        models: Arc<Models>,
        harness: Harness,
        schedule_bash: Option<PathBuf>,
    ) -> Result<Self, AshError> {
        let catalog = Self::select_model(&store, &config, models).await?;
        let route: Arc<str> = catalog.selected.as_str().into();
        store.initialize_host(route.clone()).await?;
        let model = RuntimeModel {
            route,
            injected: None,
            models: catalog.models.clone(),
            tool: None,
            tools: if harness.builtins {
                HostTools::default().with_collaboration()
            } else {
                HostTools::default()
            },
            workspace_context: crate::execution::WorkspaceContext::Configured,
        };
        Ok(Self::start(
            store,
            config,
            catalog,
            harness,
            model,
            schedule_bash,
        ))
    }

    /// Start an isolated preview with a caller-resolved model and private data directory.
    /// Explicit resume only accepts the same flat preview schema.
    #[doc(hidden)]
    pub async fn start_flat_preview(
        data_dir: PathBuf,
        route: String,
        client: Arc<dyn ModelClient>,
        context_window: usize,
        models: Arc<Models>,
        resume: bool,
    ) -> Result<Self, AshError> {
        if route.trim().is_empty() {
            return Err(AshError::Config(
                "Flat preview requires a model route".into(),
            ));
        }
        if context_window == 0 {
            return Err(AshError::Config(
                "Flat preview requires a positive context window".into(),
            ));
        }
        let store = Store::open_flat_preview(data_dir.clone(), resume).await?;
        Self::start_injected(
            store,
            AppConfig {
                data_dir,
                model: Some(route.clone()),
                profile: "flat-preview".into(),
                skill: None,
            },
            RuntimeModel {
                route: route.into(),
                injected: Some((client, context_window)),
                models,
                tool: None,
                tools: HostTools::default().with_collaboration(),
                // Injected previews have no host instruction or extension grant.
                workspace_context: crate::execution::WorkspaceContext::Disabled,
            },
        )
        .await
    }
}

pub(super) async fn load_models(config: &AppConfig) -> Result<Arc<Models>, AshError> {
    let options = config.clone();
    tokio::task::spawn_blocking(move || Models::load(&options))
        .await
        .map_err(|error| AshError::Config(error.into()))?
        .map_err(|error| AshError::Config(error.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BotConfiguration, BotProfile, CreateBot};
    use ash_core::{ModelRequest, ModelStream, ProtocolError, SessionId};
    use rusqlite::{Connection, OpenFlags};
    use std::{fs, io::ErrorKind, path::Path};

    struct UnusedModel;

    impl ModelClient for UnusedModel {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            panic!("preview startup and project creation must not contact a model");
        }
    }

    fn fixture_parent() -> tempfile::TempDir {
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        fs::create_dir_all(&target).unwrap();
        tempfile::tempdir_in(target).unwrap()
    }

    async fn start(path: PathBuf) -> Result<App, AshError> {
        open(path, false).await
    }

    async fn open(path: PathBuf, resume: bool) -> Result<App, AshError> {
        App::start_flat_preview(
            path,
            "fixture/text".into(),
            Arc::new(UnusedModel),
            ash_agent::DEFAULT_MAX_CONTEXT_TOKENS,
            Arc::default(),
            resume,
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
            ash_migrate::LockedDirectory::acquire(&path),
            Err(ash_migrate::InspectionError::InUse)
        ));
        assert!(!path.join(ash_migrate::FLAT_PREVIEW_DATABASE).exists());
        app.shutdown().await.unwrap();
        let db =
            Connection::open_with_flags(path.join("ash.sqlite3"), OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        ash_migrate::verify_item_schema(&db).unwrap();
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
    async fn item_host_refuses_preview_files_instead_of_starting_an_empty_database() {
        let dir = tempfile::tempdir().unwrap();
        let preview = dir.path().join(ash_migrate::FLAT_PREVIEW_DATABASE);
        let db = Connection::open(&preview).unwrap();
        ash_migrate::initialize_flat_preview(&db).unwrap();
        drop(db);
        let before = fs::read(&preview).unwrap();
        let error = Store::open_item(dir.path().to_owned()).await.err().unwrap();
        assert!(error.to_string().contains("contains a flat preview"));
        assert!(!dir.path().join("ash.sqlite3").exists());
        assert_eq!(fs::read(&preview).unwrap(), before);
        let native = dir.path().join("ash.sqlite3");
        fs::rename(preview, &native).unwrap();
        let error = Store::open_item(dir.path().to_owned()).await.err().unwrap();
        assert!(error.to_string().contains("unsupported database schema 13"));
        assert_eq!(fs::read(native).unwrap(), before);
    }

    #[tokio::test]
    async fn item_host_runs_a_due_bot_script_and_records_its_output() {
        use crate::{ScheduleAction, ScheduleConfig, ScheduleNotification, ScheduleRunStatus};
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
                        interval_seconds: 3600,
                        action: ScheduleAction::Script {
                            script: "sleep 0.1; printf 'fixture output'".into(),
                            notify: ScheduleNotification::None,
                            timeout_seconds: Some(5),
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
                assert!(request.context.context_updates().is_empty());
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
        let app = App::start_flat_preview(
            parent.path().join("data"),
            "fixture/old".into(),
            models.clone(),
            models.context_window("fixture/old").unwrap(),
            models,
            false,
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
    async fn flat_preview_creates_a_private_candidate_database_and_keeps_committed_data() {
        let parent = fixture_parent();
        let data = parent.path().join("data");
        let workspace = parent.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let (first, second) = tokio::join!(start(data.clone()), start(data.clone()));
        let app = match (first, second) {
            (Ok(app), Err(AshError::Io(error))) | (Err(AshError::Io(error)), Ok(app)) => {
                assert_eq!(error.kind(), ErrorKind::AlreadyExists);
                app
            }
            _ => panic!("exactly one writer must create the preview directory"),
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
            .create_project(workspace, Some("Preview".into()))
            .await
            .unwrap();
        let bot_id = SessionId::new();
        let bot = app
            .create_bot(CreateBot {
                id: bot_id,
                config: BotConfiguration {
                    name: "Persistent preview bot".into(),
                    model: None,
                    profile: BotProfile::builtin().unwrap(),
                    allowed_projects: vec![project.id],
                    enabled: true,
                },
            })
            .await
            .unwrap();
        let expected_bot_directory = data.join("bots").join(bot_id.to_string()).join("workspace");
        assert_eq!(bot.workspace.directory, expected_bot_directory);
        assert!(expected_bot_directory.is_dir());
        assert_eq!(
            app.bot(bot_id).await.unwrap().configuration.name,
            "Persistent preview bot"
        );
        app.shutdown().await.unwrap();

        let database = data.join("flat-preview.sqlite3");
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
        assert_eq!(name, "Preview");
        ash_migrate::verify_flat_preview(&persisted).unwrap();
        drop(persisted);
        let resumed = open(data.clone(), true).await.unwrap();
        assert!(
            open(data, true).await.is_err(),
            "a second writer cannot resume the same directory"
        );
        assert_eq!(
            resumed.bot(bot_id).await.unwrap().configuration.name,
            "Persistent preview bot"
        );
        resumed.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn flat_preview_resume_rejects_an_incompatible_database_without_rewriting_it() {
        let parent = fixture_parent();
        let data = parent.path().join("data");
        fs::create_dir(&data).unwrap();
        let database = data.join("flat-preview.sqlite3");
        let conn = Connection::open(&database).unwrap();
        conn.execute_batch("CREATE TABLE unrelated (id INTEGER);")
            .unwrap();
        drop(conn);
        let original = fs::read(&database).unwrap();
        assert!(matches!(open(data, true).await, Err(AshError::Config(_))));
        assert_eq!(fs::read(&database).unwrap(), original);
    }

    #[tokio::test]
    async fn flat_preview_never_reuses_existing_paths_or_creates_parents() {
        let parent = fixture_parent();
        let dir = parent.path().join("existing-dir");
        fs::create_dir(&dir).unwrap();
        let file = parent.path().join("existing-file");
        fs::write(&file, "original").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link = parent.path().join("link");
            let dangling = parent.path().join("dangling");
            let missing = parent.path().join("missing-target");
            symlink(&dir, &link).unwrap();
            symlink(&missing, &dangling).unwrap();
            assert!(
                matches!(start(link).await, Err(AshError::Io(error)) if error.kind() == ErrorKind::AlreadyExists)
            );
            assert!(
                matches!(start(dangling).await, Err(AshError::Io(error)) if error.kind() == ErrorKind::AlreadyExists)
            );
            assert!(!missing.exists());
        }
        assert!(
            matches!(start(dir.clone()).await, Err(AshError::Io(error)) if error.kind() == ErrorKind::AlreadyExists)
        );
        assert!(
            matches!(start(file.clone()).await, Err(AshError::Io(error)) if error.kind() == ErrorKind::AlreadyExists)
        );
        let missing_parent = parent.path().join("missing-parent");
        assert!(
            matches!(start(missing_parent.join("data")).await, Err(AshError::Io(error)) if error.kind() == ErrorKind::NotFound)
        );
        assert!(matches!(
            start(PathBuf::from("relative-preview")).await,
            Err(AshError::Config(_))
        ));
        assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
        assert_eq!(fs::read_to_string(file).unwrap(), "original");
        assert!(!missing_parent.exists());
    }
}
