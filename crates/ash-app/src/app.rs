#[path = "app_bots.rs"]
mod bot_management;
pub use bot_management::BotView;
#[path = "app_sessions.rs"]
mod sessions;
#[path = "app_startup.rs"]
mod startup;
pub use sessions::{AgentMessage, ChildReceipt, ChildRequest, ChildSource};

use crate::{
    harness::Resources,
    models::{Catalog, SharedCatalog},
    runtime::{Command, Queued, Runtime},
    storage::{Result, Store},
    AppConfig, Harness, Models, Project,
};
use ash_core::{AppError, AshError, BranchId, Input, ItemId, ProjectId, SessionId};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::{
    runtime::Handle,
    sync::{mpsc, oneshot, Mutex, Semaphore},
    task::JoinHandle,
};

/// Options applied atomically when creating an ordinary root session.
#[derive(Default)]
pub struct SessionOptions {
    pub git_branch: crate::GitBranch,
    pub child_model: Option<String>,
}

pub struct App {
    pub(crate) terminals: Arc<crate::terminal::Terminals>,
    instance_id: uuid::Uuid,
    config: Arc<AppConfig>,
    pub(crate) resources: Arc<Resources>,
    pub(crate) catalog: SharedCatalog,
    pub(crate) store: Store,
    sender: mpsc::Sender<Queued>,
    control: mpsc::Sender<Queued>,
    bytes: Arc<Semaphore>,
    closing: AtomicBool,
    model_route: Arc<str>,
    pub(crate) executor: Handle,
    task: Mutex<Option<JoinHandle<Result<()>>>>,
}
impl App {
    async fn select_model(
        store: &Store,
        config: &AppConfig,
        models: Arc<Models>,
    ) -> Result<Catalog> {
        let saved = store.preference("model".into()).await?;
        let selected = models
            .select(config.model.as_deref(), saved.as_deref())
            .map_err(|error| AshError::Config(error.into()))?;
        if config.model.is_some() {
            store
                .set_preference("model".into(), selected.clone())
                .await?;
        }
        Ok(Catalog { models, selected })
    }

    fn start(
        store: Store,
        config: AppConfig,
        catalog: Catalog,
        harness: Harness,
        model: crate::runtime::dispatch::RuntimeModel,
    ) -> Self {
        let config = Arc::new(config);
        let (sender, receiver) = mpsc::channel(128);
        let (control, controls) = mpsc::channel(16);
        let bytes = Arc::new(Semaphore::new(16 * 1024 * 1024));
        let resources = Arc::new(Resources::new(
            config.clone(),
            sender.downgrade(),
            bytes.clone(),
            harness,
        ));
        let catalog = Arc::new(parking_lot::RwLock::new(catalog));
        let model_route = model.route.clone();
        let runtime = Runtime::new(store.clone(), resources.clone(), catalog.clone(), model);
        let executor = Handle::current();
        let task = executor.spawn(runtime.run(receiver, controls));
        Self {
            terminals: Arc::default(),
            instance_id: uuid::Uuid::new_v4(),
            config,
            resources,
            catalog,
            store,
            sender,
            control,
            bytes,
            closing: AtomicBool::new(false),
            model_route,
            executor,
            task: Mutex::new(Some(task)),
        }
    }
    pub fn data_directory(&self) -> &Path {
        &self.config.data_dir
    }
    pub fn instance_id(&self) -> uuid::Uuid {
        self.instance_id
    }

    pub(crate) fn ensure_open(&self) -> Result<()> {
        if self.closing.load(Ordering::Acquire) {
            return Err(AppError::StorageUnavailable.into());
        }
        Ok(())
    }
    pub(crate) fn write_budget(
        &self,
        bytes: usize,
    ) -> Result<Option<tokio::sync::OwnedSemaphorePermit>> {
        write_budget(&self.bytes, bytes)
    }
    pub(crate) async fn call<T>(
        &self,
        control: bool,
        weight: usize,
        build: impl FnOnce(oneshot::Sender<Result<T>>) -> Command,
    ) -> Result<T> {
        self.ensure_open()?;
        request(
            if control { &self.control } else { &self.sender },
            &self.bytes,
            weight,
            build,
        )
        .await
    }
    pub async fn projects(&self) -> Result<Vec<Project>> {
        self.ensure_open()?;
        self.store.projects().await
    }
    /// Read a project only if it is visible in the navigation directory.
    pub async fn listed_project(&self, id: ProjectId) -> Result<Project> {
        self.ensure_open()?;
        self.store
            .listed_project(id)
            .await?
            .ok_or(AppError::NotFound.into())
    }
    /// Look up a registered workspace by its canonical directory, without filesystem I/O.
    /// Unlike the navigation list, this includes workspaces owned by live Bots.
    pub async fn registered_workspace(&self, directory: PathBuf) -> Result<Project> {
        self.ensure_open()?;
        self.store.registered_workspace(&directory).await
    }
    /// Atomically create an ordinary root Session and its first follow-up input.
    pub async fn start_session(
        &self,
        id: SessionId,
        project_id: ProjectId,
        model: String,
        item_id: ItemId,
        input: Input,
    ) -> Result<BranchId> {
        self.start_session_with_options(
            id,
            project_id,
            model,
            item_id,
            input,
            SessionOptions::default(),
        )
        .await
    }

    pub async fn start_session_with_options(
        &self,
        id: SessionId,
        project_id: ProjectId,
        model: String,
        item_id: ItemId,
        input: Input,
        options: SessionOptions,
    ) -> Result<BranchId> {
        self.create_root(
            crate::storage::session_access::RootRequest {
                id,
                project: project_id,
                config: self.root_config(model)?,
                child_model: options.child_model,
                first: Some((item_id, input)),
            },
            options.git_branch,
        )
        .await
        .map(|scope| scope.branch_id)
    }

    /// Create a root Session with a complete, fixed definition and resolved model.
    /// This trusted Rust API never deserializes Tool/Extension executors from configuration.
    /// Exact retries reuse the ID; a different definition under that ID conflicts.
    pub async fn create_session_with_config(
        &self,
        id: SessionId,
        project_id: ProjectId,
        config: ash_agent::AgentConfig,
    ) -> Result<()> {
        let mut config = config;
        config.profile = config
            .profile
            .map(ash_agent::Profile::validate_configuration)
            .transpose()?;
        self.create_root(
            crate::storage::session_access::RootRequest {
                id,
                project: project_id,
                config,
                child_model: None,
                first: None,
            },
            crate::GitBranch::default(),
        )
        .await
        .map(drop)
    }

    /// Inspect the fixed workspace reference without resolving files or enabling work.
    /// The Session's project_id remains its product/list/subscription ownership.
    pub async fn workspace(&self, session: SessionId) -> Result<Project> {
        self.ensure_open()?;
        self.store.read_workspace(session).await
    }

    pub async fn item_image(
        &self,
        session_id: SessionId,
        item_id: ItemId,
        content_index: u64,
    ) -> Result<crate::Attachment> {
        self.ensure_open()?;
        self.store
            .read_attachment(
                session_id,
                None,
                item_id,
                content_index,
                self.model_route.clone(),
            )
            .await
    }

    pub async fn stop(&self, root_id: SessionId) -> Result<()> {
        self.ensure_open()?;
        let settled = self.store.stop_root_dispatch(root_id).await?;
        self.wait_for_stop(settled).await
    }
    pub(crate) async fn wait_for_stop(&self, settled: ash_core::CancellationToken) -> Result<()> {
        tokio::select! {
            biased;
            _ = settled.cancelled() => Ok(()),
            _ = self.store.shutdown.cancelled() => Err(AppError::StorageUnavailable.into()),
        }
    }
    pub async fn resume(&self, root_id: SessionId) -> Result<()> {
        self.ensure_open()?;
        if self.store.is_bot_root(root_id).await? {
            return self.set_bot_enabled(root_id, true).await.map(drop);
        }
        let scopes = self
            .store
            .resume_root(root_id, self.model_route.clone())
            .await?;
        for scope in scopes {
            let decision = self.resources.host.decide_idle(
                &self.store,
                scope,
                crate::plugin::IdleReason::Resumed,
                0,
                None,
            );
            tokio::select! {
                biased;
                _ = self.store.shutdown.cancelled() => return Err(AppError::StorageUnavailable.into()),
                result = decision => result?,
            }
        }
        Ok(())
    }

    pub async fn compact(&self, session_id: SessionId, expected_revision: u64) -> Result<()> {
        self.call(false, 0, |reply| Command::Compact {
            session_id,
            expected_revision,
            reply,
        })
        .await
    }
    pub async fn set_model(
        &self,
        session_id: SessionId,
        model: String,
        expected_revision: u64,
    ) -> Result<()> {
        self.ensure_open()?;
        self.validate_model(&model)?;
        let permit = self.write_budget(model.len())?;
        self.store
            .set_session_model(
                session_id,
                crate::storage::catalog::ModelChange::Main(ash_core::ModelId::new(model)),
                expected_revision,
                self.model_route.clone(),
                permit,
            )
            .await
    }

    /// Override the model used for new agents of this root only.
    pub async fn set_child_model(
        &self,
        session_id: SessionId,
        model: Option<String>,
        expected_revision: u64,
    ) -> Result<()> {
        self.ensure_open()?;
        if let Some(value) = &model {
            self.validate_model(value)?;
        }
        let permit = self.write_budget(model.as_ref().map_or(0, String::len))?;
        self.store
            .set_session_model(
                session_id,
                crate::storage::catalog::ModelChange::Child(model),
                expected_revision,
                self.model_route.clone(),
                permit,
            )
            .await
    }

    pub(crate) async fn models(&self, current: Option<String>) -> Result<crate::ModelList> {
        self.ensure_open()?;
        let catalog = self.catalog.read();
        let current = current.unwrap_or_else(|| catalog.selected.clone());
        Ok(crate::ModelList {
            choices: catalog.models.choices(&current, &[]),
            current,
        })
    }
    pub(crate) async fn replace_models(&self, config: crate::ModelConfiguration) -> Result<()> {
        self.ensure_open()?;
        let weight = serde_json::to_vec(&config)
            .map_err(|error| AshError::Config(error.into()))?
            .len();
        let permit = self.write_budget(weight)?;
        let order = self.store.model_save.clone().lock_owned().await;
        self.ensure_open()?;
        if self.store.control.read().shutdown {
            return Err(AppError::StorageUnavailable.into());
        }
        let store = self.store.clone();
        let catalog = self.catalog.clone();
        let path = self.config.data_dir.join("model.yaml");
        let (reply, result) = oneshot::channel();
        self.executor.spawn(async move {
            let _permit = permit;
            let _order = order;
            let outcome = async {
                let replacement = tokio::task::spawn_blocking(move || {
                    crate::settings::write_models(&path, config)
                })
                .await
                .map_err(|error| AshError::Config(error.into()))?
                .map_err(|error| AshError::Config(error.into()))?;
                store.publish_models(catalog, replacement.value).await?;
                replacement.durability.map_err(Into::into)
            }
            .await;
            let _ = reply.send(outcome);
        });
        result.await.map_err(|_| AppError::OutcomeUnknown)?
    }
    pub async fn reload_skills(&self) -> Result<()> {
        self.ensure_open()?;
        self.resources.refresh(crate::plugin::Refresh::Skills);
        Ok(())
    }
    /// Read the authoritative ordinary and optional child defaults.
    pub async fn model_defaults(&self) -> Result<crate::ModelDefaults> {
        self.ensure_open()?;
        self.store.model_defaults(self.catalog.clone()).await
    }
    /// Set the child default, or clear it to follow the ordinary default.
    pub async fn set_child_default_model(&self, model: Option<String>) -> Result<()> {
        self.ensure_open()?;
        let permit = self.write_budget(model.as_ref().map_or(0, String::len))?;
        self.store
            .set_model_preference(self.catalog.clone(), model, true, permit)
            .await
    }
    pub async fn set_default_model(&self, model: String) -> Result<()> {
        self.ensure_open()?;
        let permit = self.write_budget(model.len())?;
        self.store
            .set_model_preference(self.catalog.clone(), Some(model), false, permit)
            .await
    }
    pub async fn drain(&self, root_id: SessionId) -> Result<()> {
        self.ensure_open()?;
        self.store.wait_for_drain(root_id).await
    }
    /// Shut down the Runtime and wait for it to release the Store.
    /// Dropping this wait does not cancel an initiated shutdown.
    pub async fn shutdown(&self) -> Result<()> {
        let mut task = self.task.lock().await;
        if !self.closing.swap(true, Ordering::AcqRel) {
            if let Some(runtime) = task.take() {
                let terminals = self.terminals.clone();
                let control = self.control.clone();
                *task = Some(self.executor.spawn(async move {
                    let (result, ()) =
                        tokio::join!(shutdown_runtime(control, runtime), terminals.shutdown());
                    result
                }));
            }
        }
        let Some(handle) = task.as_mut() else {
            return Ok(());
        };
        // The App retains the handle until a waiter actually observes completion.
        let result = handle.await;
        *task = None;
        result.map_err(|error| AshError::Storage(error.into()))?
    }
}

async fn shutdown_runtime(
    control: mpsc::Sender<Queued>,
    runtime: JoinHandle<Result<()>>,
) -> Result<()> {
    let (reply, result) = oneshot::channel();
    let sent = control
        .send(Queued {
            command: Command::Shutdown { reply },
            _bytes: None,
        })
        .await;
    runtime
        .await
        .map_err(|error| AshError::Storage(error.into()))??;
    sent.map_err(|_| AppError::StorageUnavailable)?;
    result.await.map_err(|_| AppError::StorageUnavailable)?
}

pub(crate) fn write_budget(
    bytes: &Arc<Semaphore>,
    weight: usize,
) -> Result<Option<tokio::sync::OwnedSemaphorePermit>> {
    if weight == 0 {
        return Ok(None);
    }
    bytes
        .clone()
        .try_acquire_many_owned(u32::try_from(weight).map_err(|_| AppError::PayloadTooLarge)?)
        .map(Some)
        .map_err(|_| AppError::Overloaded.into())
}

pub(crate) async fn request<T>(
    sender: &mpsc::Sender<Queued>,
    bytes: &Arc<Semaphore>,
    weight: usize,
    build: impl FnOnce(oneshot::Sender<Result<T>>) -> Command,
) -> Result<T> {
    let permit = write_budget(bytes, weight)?;
    let (reply, result) = oneshot::channel();
    sender
        .try_send(Queued {
            command: build(reply),
            _bytes: permit,
        })
        .map_err(|_| AppError::Overloaded)?;
    result.await.map_err(|_| AppError::StorageUnavailable)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn opening_the_host_preserves_the_saved_default_model() {
        let dir = tempfile::tempdir().unwrap();
        let config = AppConfig {
            data_dir: dir.path().into(),
            ..Default::default()
        };
        let models = Arc::new(
            Models::from_config(
                serde_json::from_value(serde_json::json!({
                    "providers": {"p": {"api_key": "test", "models": {
                        "a": {"protocol": "openai"},
                        "b": {"protocol": "openai"}
                    }}}
                }))
                .unwrap(),
            )
            .unwrap(),
        );
        let app = App::open(config.clone(), models.clone()).await.unwrap();
        app.set_default_model("p/b".into()).await.unwrap();
        app.shutdown().await.unwrap();

        let reopened = App::open(config, models).await.unwrap();
        assert_eq!(reopened.models(None).await.unwrap().current, "p/b");
        reopened.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn concurrent_extension_saves_share_and_release_the_command_byte_budget() {
        let dir = tempfile::tempdir().unwrap();
        let models = Models::from_config(
            serde_json::from_value(serde_json::json!({
                "providers": {"fixture": {"api_key": "fixture", "models": {
                    "model": {"protocol": "openai", "context_window": 200000}
                }}}
            }))
            .unwrap(),
        )
        .unwrap();
        let app = App::open(
            AppConfig {
                data_dir: dir.path().into(),
                ..Default::default()
            },
            Arc::new(models),
        )
        .await
        .unwrap();
        app.save_extension_configuration(crate::ExtensionConfiguration::default())
            .await
            .unwrap();
        let path = dir.path().join("extensions.json");
        let saved = std::fs::read(&path).unwrap();
        // Exercise the real shared budget with small fixtures instead of multi-megabyte files.
        app.bytes
            .forget_permits(app.bytes.available_permits() - 1024);
        let first = crate::ExtensionConfiguration {
            disabled_skills: ["a".repeat(600)].into(),
            ..Default::default()
        };
        let second = crate::ExtensionConfiguration {
            disabled_skills: ["b".repeat(600)].into(),
            ..Default::default()
        };
        let first_weight = serde_json::to_vec(&first).unwrap().len();
        let second_weight = serde_json::to_vec(&second).unwrap().len();
        let budget = app.bytes.available_permits();
        assert!(first_weight < budget && second_weight < budget);
        assert!(first_weight + second_weight > budget);

        let first = app.save_extension_configuration(first);
        tokio::pin!(first);
        // Poll without yielding: on this executor Runtime cannot consume the queued save yet.
        assert!(futures::poll!(first.as_mut()).is_pending());
        assert_eq!(app.bytes.available_permits(), budget - first_weight);
        assert!(matches!(
            app.save_extension_configuration(second.clone()).await,
            Err(AshError::App(AppError::Overloaded))
        ));
        assert_eq!(std::fs::read(&path).unwrap(), saved);

        first.await.unwrap();
        assert_eq!(app.bytes.available_permits(), budget);
        app.save_extension_configuration(second.clone())
            .await
            .unwrap();
        assert_eq!(app.bytes.available_permits(), budget);
        assert_eq!(
            app.extension_configuration().await.unwrap().disabled_skills,
            second.disabled_skills
        );
        app.shutdown().await.unwrap();
    }
}
