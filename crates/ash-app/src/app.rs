use std::{
    collections::HashMap,
    future::Future,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, RwLock,
    },
};

use anyhow::{Context, Result};
use ash_agent::{AgentConfig, ForkedSession, Session};
use ash_collab::AgentControl;
use ash_core::{SessionId, SessionSummary, SessionView, TurnId};
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::{
    canonical_working_dir,
    models::Catalog,
    persistence::replace_file,
    project::{build_environment_with_tools, Environment},
    state::{AppState, StateStore},
    workspace_session_directory, AppConfig, ModelCatalog, Models, Project,
};

struct ManagedSession {
    session: Session,
    control: AgentControl,
    directory: PathBuf,
}

/// Application resources and root lifetimes. Execution state stays in each Session actor.
pub struct App {
    config: AppConfig,
    models: Option<Arc<Models>>,
    initial_model: String,
    state: Arc<StateStore>,
    catalog: Arc<dyn ModelCatalog>,
    projects: Arc<Mutex<Vec<Project>>>,
    environments: Mutex<HashMap<PathBuf, Arc<Environment>>>,
    sessions: Arc<Sessions>,
}

#[derive(Default)]
struct Sessions {
    roots: RwLock<HashMap<SessionId, ManagedSession>>,
    lifecycle: Mutex<()>,
    stopping: AtomicBool,
}

impl Drop for Sessions {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        let roots = self
            .roots
            .get_mut()
            .unwrap_or_else(|error| error.into_inner())
            .drain()
            .map(|(_, root)| root)
            .collect::<Vec<_>>();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                for root in roots {
                    let _ = root.session.close().await;
                    let _ = root.control.close(root.session.id()).await;
                }
            });
        }
    }
}

impl App {
    pub async fn load(config: AppConfig) -> Result<Self> {
        let options = config.clone();
        let (models, initial_model, state, projects) = tokio::task::spawn_blocking(move || {
            let models = Models::load(&options)?;
            let mut state = AppState::load(&options.data_dir)?;
            let selected = models.select(options.model.as_deref(), state.model.as_deref())?;
            state.model = Some(selected.clone());
            let path = options.data_dir.join("projects.json");
            let projects = match std::fs::read(&path) {
                Ok(bytes) => serde_json::from_slice::<Vec<Project>>(&bytes)
                    .with_context(|| format!("invalid project registry: {}", path.display()))?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(error) => return Err(error.into()),
            };
            anyhow::ensure!(
                projects
                    .iter()
                    .all(|project| project.directory.is_absolute()),
                "project registry contains a relative directory"
            );
            Ok::<_, anyhow::Error>((models, selected, state, projects))
        })
        .await??;
        let state = StateStore::new(state, Some(config.data_dir.clone()));
        let catalog = Arc::new(Catalog {
            models: models.clone(),
            state: state.clone(),
        });
        Ok(Self {
            config,
            models: Some(models),
            initial_model,
            state,
            catalog,
            projects: Arc::new(Mutex::new(projects)),
            environments: Mutex::new(HashMap::new()),
            sessions: Arc::default(),
        })
    }

    /// Embed an already assembled runtime, including custom model clients.
    /// The project must resolve to an existing directory.
    pub fn with_runtime(
        project: Project,
        control: AgentControl,
        config: AgentConfig,
        catalog: Arc<dyn ModelCatalog>,
    ) -> Result<Self> {
        let project = project.canonicalize()?;
        Ok(Self {
            config: AppConfig {
                data_dir: control.runtime().session_directory(),
                ..Default::default()
            },
            models: None,
            initial_model: config.model.as_str().into(),
            state: StateStore::new(
                AppState {
                    model: Some(config.model.as_str().into()),
                    ..Default::default()
                },
                None,
            ),
            catalog,
            projects: Arc::new(Mutex::new(vec![project.clone()])),
            environments: Mutex::new(HashMap::from([(
                project.directory,
                Arc::new(Environment { control, config }),
            )])),
            sessions: Arc::default(),
        })
    }

    /// Directory containing global model and extension configuration.
    pub fn data_directory(&self) -> &std::path::Path {
        &self.config.data_dir
    }

    pub fn catalog(&self) -> Arc<dyn ModelCatalog> {
        self.catalog.clone()
    }

    pub async fn projects(&self) -> Vec<Project> {
        self.projects.lock().await.clone()
    }

    /// Create missing directories, then register one canonical directory identity.
    pub async fn create_project(
        &self,
        directory: PathBuf,
        name: Option<String>,
    ) -> Result<Project> {
        self.sessions.require_open()?;
        let directory = tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&directory).with_context(|| {
                format!("cannot create project directory: {}", directory.display())
            })?;
            canonical_working_dir(directory)
        })
        .await??;
        let projects = self.projects.clone().lock_owned().await;
        if let Some(project) = projects
            .iter()
            .find(|project| project.directory == directory)
        {
            return Ok(project.clone());
        }
        let project = Project { directory, name };
        let mut candidate = projects.clone();
        candidate.push(project.clone());
        self.save_projects(projects, candidate).await?;
        Ok(project)
    }

    pub async fn rename_project(&self, project: &Project, name: Option<String>) -> Result<Project> {
        let projects = self.projects.clone().lock_owned().await;
        let mut candidate = projects.clone();
        let entry = candidate
            .iter_mut()
            .find(|entry| entry.directory == project.directory)
            .context("project is not registered")?;
        entry.name = name;
        let renamed = entry.clone();
        self.save_projects(projects, candidate).await?;
        Ok(renamed)
    }

    /// Remove navigation only. Code, history and active sessions retain their lifetimes.
    pub async fn remove_project(&self, project: &Project) -> Result<()> {
        let projects = self.projects.clone().lock_owned().await;
        let candidate = projects
            .iter()
            .filter(|entry| entry.directory != project.directory)
            .cloned()
            .collect::<Vec<_>>();
        self.save_projects(projects, candidate).await?;
        Ok(())
    }

    async fn save_projects(
        &self,
        mut projects: OwnedMutexGuard<Vec<Project>>,
        candidate: Vec<Project>,
    ) -> Result<()> {
        let bytes = serde_json::to_vec(&candidate)?;
        let directory = self.config.data_dir.clone();
        // The worker owns the lock through publication, even if the caller disconnects.
        tokio::task::spawn_blocking(move || -> Result<()> {
            replace_file(&directory.join("projects.json"), &bytes)?;
            *projects = candidate;
            std::fs::File::open(directory)?.sync_all()?;
            Ok(())
        })
        .await??;
        Ok(())
    }

    async fn environment(&self, project: &Project) -> Result<Arc<Environment>> {
        let mut environments = self.environments.lock().await;
        if let Some(environment) = environments.get(&project.directory) {
            return Ok(environment.clone());
        }
        let config = self.config.clone();
        let project = project.clone();
        let models = self
            .models
            .clone()
            .context("embedded application has no environment for this project")?;
        let model = self.initial_model.clone();
        let directory = project.directory.clone();
        let extensions = self.extension_configuration().await?;
        let mut mcp = ash_agent::McpManager::new();
        for extension in extensions
            .mcp_servers
            .iter()
            .filter(|server| server.enabled)
        {
            tokio::time::timeout(
                std::time::Duration::from_secs(15),
                mcp.connect(extension.config.clone()),
            )
            .await
            .context("MCP connection timed out")??;
        }
        let tools = mcp.discover_tools().await;
        let environment = Arc::new(
            tokio::task::spawn_blocking(move || {
                build_environment_with_tools(&config, models, &model, &project, tools, &extensions)
            })
            .await??,
        );
        environments.insert(directory, environment.clone());
        Ok(environment)
    }

    pub async fn new_session(&self, project: &Project) -> Result<Session> {
        self.sessions.require_open()?;
        let project = resolve_project(project).await?;
        let environment = self.environment(&project).await?;
        let catalog = self.catalog.clone();
        let models = self.models.clone();
        let state = self.state.clone();
        self.sessions
            .run(move |sessions| async move {
                sessions.require_open()?;
                let mut config = environment.config.clone();
                if let Some(model) = state
                    .snapshot()
                    .model
                    .clone()
                    .filter(|model| model != config.model.as_str())
                {
                    let model = match &models {
                        Some(models) => models.select(None, Some(&model))?,
                        None => model,
                    };
                    config.max_context_tokens = catalog.resolve(&model)?.context_window;
                    config.model = ash_core::ModelId::new(model);
                }
                let session = environment.control.runtime().start_async(&config).await?;
                sessions.retain(&project, session.clone(), environment.control.clone());
                let model = session.configuration().await?.model;
                if let Err(error) = state.remember(model.as_str().into()).await {
                    tracing::warn!(%error, "cannot save application state");
                }
                Ok(session)
            })
            .await
    }

    /// Reuse an active root instead of opening another persistence writer.
    pub async fn resume_session(
        &self,
        project: &Project,
        id: SessionId,
    ) -> Result<Option<Session>> {
        self.sessions.require_open()?;
        let project = resolve_project(project).await?;
        let environment = self.environment(&project).await?;
        self.sessions
            .run(move |sessions| async move {
                sessions.require_open()?;
                if let Some(root) = sessions
                    .roots
                    .read()
                    .unwrap_or_else(|error| error.into_inner())
                    .get(&id)
                {
                    anyhow::ensure!(
                        root.directory == project.directory,
                        "session belongs to another project"
                    );
                    if !root.session.is_closed() {
                        return Ok(Some(root.session.clone()));
                    }
                }
                let Some(session) = environment.control.runtime().resume(id).await? else {
                    return Ok(None);
                };
                sessions.retain(&project, session.clone(), environment.control.clone());
                Ok(Some(session))
            })
            .await
    }

    pub async fn fork_session(
        &self,
        session: &Session,
        turn: Option<TurnId>,
    ) -> Result<Option<ForkedSession>> {
        let session = session.clone();
        self.sessions
            .run(move |sessions| async move {
                sessions.require_open()?;
                let (control, project) = {
                    let roots = sessions
                        .roots
                        .read()
                        .unwrap_or_else(|error| error.into_inner());
                    let root = roots
                        .get(&session.id())
                        .context("session is not managed by this application")?;
                    anyhow::ensure!(
                        root.session.same_actor(&session),
                        "session is not managed by this application"
                    );
                    (
                        root.control.clone(),
                        Project {
                            directory: root.directory.clone(),
                            name: None,
                        },
                    )
                };
                let fork = match turn {
                    Some(turn) => session.fork_at(turn).await?,
                    None => session.undo().await?,
                };
                if let Some(fork) = &fork {
                    sessions.retain(&project, fork.session.clone(), control);
                }
                Ok(fork)
            })
            .await
    }

    /// Retain a root created by an embedding application's registered runtime.
    pub async fn attach_session(&self, project: &Project, session: Session) -> Result<()> {
        self.sessions.require_open()?;
        let project = resolve_project(project).await?;
        anyhow::ensure!(
            session.identity().is_root(),
            "only root sessions are managed by App"
        );
        let environment = self.environment(&project).await?;
        self.sessions
            .run(move |sessions| async move {
                sessions.require_open()?;
                anyhow::ensure!(
                    environment
                        .control
                        .runtime()
                        .session(session.id())
                        .is_some_and(|registered| registered.same_actor(&session)),
                    "session belongs to another runtime"
                );
                sessions.retain(&project, session, environment.control.clone());
                Ok(())
            })
            .await
    }

    pub fn view(&self, session: &Session) -> SessionView {
        self.sessions
            .roots
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(&session.id())
            .map_or_else(
                || SessionView {
                    session: session.snapshot(),
                    collaboration: None,
                },
                |root| root.control.view(session),
            )
    }

    /// Return an active root session retained by this application.
    pub fn session(&self, id: SessionId) -> Option<Session> {
        self.sessions
            .roots
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(&id)
            .map(|root| root.session.clone())
    }

    /// Active roots in a registered project's canonical directory, including empty sessions.
    pub fn active_sessions(&self, project: &Project) -> Vec<Session> {
        self.sessions
            .roots
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .filter(|root| root.directory == project.directory)
            .map(|root| root.session.clone())
            .collect()
    }

    pub async fn drain(&self, session: &Session) -> Result<()> {
        let control = self
            .sessions
            .roots
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(&session.id())
            .map(|root| root.control.clone())
            .context("session is not managed")?;
        control.drain(session).await?;
        Ok(())
    }

    /// Current preference for new sessions, shared by every application frontend.
    pub fn current_model(&self) -> String {
        self.state
            .snapshot()
            .model
            .clone()
            .unwrap_or_else(|| self.initial_model.clone())
    }

    /// Select a model for a draft without creating a session or persistence writer.
    pub async fn select_default_model(&self, id: String) -> Result<crate::ModelChange> {
        let selected = self.catalog.resolve(&id)?;
        let state = self.state.clone();
        self.sessions
            .run(move |sessions| async move {
                sessions.require_open()?;
                Ok(Self::remember_model(state, id, selected).await)
            })
            .await
    }

    /// Switch an idle session and remember its model for new roots and future launches.
    pub async fn select_model(&self, session: &Session, id: String) -> Result<crate::ModelChange> {
        let selected = self.catalog.resolve(&id)?;
        let session = session.clone();
        let state = self.state.clone();
        self.sessions
            .run(move |sessions| async move {
                sessions.require_open()?;
                session
                    .set_model(ash_core::ModelId::new(id.clone()), selected.context_window)
                    .await?;
                Ok(Self::remember_model(state, id, selected).await)
            })
            .await
    }

    async fn remember_model(
        state: Arc<StateStore>,
        id: String,
        selected: crate::ModelSelection,
    ) -> crate::ModelChange {
        let warning = state.remember(id).await.err().map(|error| {
            format!("Model switched, but cannot remember it for next launch: {error:#}")
        });
        crate::ModelChange { selected, warning }
    }

    /// Read metadata without creating actors, tools or model connections.
    pub async fn list_sessions(
        &self,
        project: &Project,
        excluded: Option<SessionId>,
    ) -> Result<Vec<SessionSummary>> {
        let project = resolve_project(project).await?;
        let environment = self
            .environments
            .lock()
            .await
            .get(&project.directory)
            .cloned();
        if let Some(environment) = environment {
            return Ok(environment
                .control
                .runtime()
                .list_sessions(excluded)
                .await?);
        }
        let data_dir = self.config.data_dir.clone();
        let directory = project.directory.clone();
        let session_directory =
            tokio::task::spawn_blocking(move || workspace_session_directory(&data_dir, &directory))
                .await??;
        let mut sessions = ash_agent::list_saved_sessions(&session_directory).await?;
        if let Some(id) = excluded {
            sessions.retain(|session| session.session_id != id);
        }
        Ok(sessions)
    }

    pub async fn close_session(&self, id: SessionId) -> Result<()> {
        self.sessions
            .run(move |sessions| async move { sessions.close_root(id).await })
            .await
    }

    /// Stop new roots and finish accepted lifecycle operations before closing every tree.
    pub async fn shutdown(&self) -> Result<()> {
        self.sessions.stopping.store(true, Ordering::Release);
        self.sessions
            .run(|sessions| async move { sessions.shutdown().await })
            .await
    }
}

impl Sessions {
    /// Keep the operation and its serialization guard alive after caller disconnect.
    async fn run<T, F>(
        self: &Arc<Self>,
        operation: impl FnOnce(Arc<Self>) -> F + Send + 'static,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        let sessions = self.clone();
        tokio::spawn(async move {
            let _guard = sessions.lifecycle.lock().await;
            operation(sessions.clone()).await
        })
        .await?
    }

    fn retain(&self, project: &Project, session: Session, control: AgentControl) {
        self.roots
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .insert(
                session.id(),
                ManagedSession {
                    session,
                    control,
                    directory: project.directory.clone(),
                },
            );
    }

    async fn close_root(&self, id: SessionId) -> Result<()> {
        let root = self
            .roots
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(&id)
            .map(|root| (root.session.clone(), root.control.clone()));
        let Some((session, control)) = root else {
            return Ok(());
        };
        let closed = session.close().await;
        let children = control.close(id).await;
        match closed {
            Ok(()) | Err(ash_core::AshError::Session(ash_core::SessionError::Closed)) => {}
            Err(error) => return Err(error.into()),
        }
        children?;
        self.roots
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&id);
        Ok(())
    }

    async fn shutdown(&self) -> Result<()> {
        let roots = self
            .roots
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .keys()
            .copied()
            .collect::<Vec<_>>();
        let mut failures = Vec::new();
        for id in roots {
            if let Err(error) = self.close_root(id).await {
                failures.push(error.to_string());
            }
        }
        anyhow::ensure!(
            failures.is_empty(),
            "application shutdown failed: {}",
            failures.join("; ")
        );
        Ok(())
    }

    fn require_open(&self) -> Result<()> {
        anyhow::ensure!(
            !self.stopping.load(Ordering::Acquire),
            "application is shutting down"
        );
        Ok(())
    }
}

async fn resolve_project(project: &Project) -> Result<Project> {
    let project = project.clone();
    tokio::task::spawn_blocking(move || project.canonicalize()).await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, StopReason};
    use std::{path::Path, time::Duration};

    #[tokio::test]
    async fn shutdown_waits_for_cancelled_resume_and_closes_restored_children() {
        use std::sync::Mutex as StdMutex;
        let directory = tempfile::tempdir().unwrap();
        let (initial, project) = embedded(directory.path());
        let root = initial.new_session(&project).await.unwrap();
        root.submit("seed").await.unwrap().wait().await.unwrap();
        let control = initial
            .environments
            .lock()
            .await
            .get(&project.directory)
            .unwrap()
            .control
            .clone();
        let created = control
            .create(
                ash_core::ToolContext {
                    identity: root.identity(),
                    cancellation: ash_core::CancellationToken::new(),
                    deadline: None,
                },
                ash_collab::AgentArgs {
                    profile: "default".into(),
                    prompt: None,
                },
            )
            .await
            .unwrap();
        let child = control
            .child_session(root.identity(), created.info.id)
            .unwrap();
        child.submit("hold").await.unwrap();
        child.history().await.unwrap();
        child.submit("hold").await.unwrap();
        initial.shutdown().await.unwrap();
        let root_id = root.id();
        drop(initial);
        drop(control);
        let config = ash_agent::Agent::new(ash_core::ModelId::new("test"), Vec::new())
            .with_profile(ash_agent::Profile::builtin("default").unwrap())
            .unwrap()
            .config();
        let (entered, enter_rx) = tokio::sync::oneshot::channel();
        let entered = Arc::new(StdMutex::new(Some(entered)));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = Arc::new(StdMutex::new(release_rx));
        let runtime = ash_agent::Runtime::new(
            Arc::new(TestModels),
            directory.path().join("journals"),
            move |config, identity| {
                if !identity.is_root() {
                    entered.lock().unwrap().take().unwrap().send(()).unwrap();
                    release_rx.lock().unwrap().recv().unwrap();
                }
                ash_agent::Agent::new(config.model.clone(), Vec::new()).configure(config)
            },
        );
        let control = AgentControl::new(runtime, vec![config.clone()]).unwrap();
        let app = Arc::new(
            App::with_runtime(
                project.clone(),
                control.clone(),
                config,
                Arc::new(TestModels),
            )
            .unwrap(),
        );
        let caller = {
            let app = app.clone();
            let project = project.clone();
            tokio::spawn(async move { app.resume_session(&project, root_id).await })
        };
        tokio::time::timeout(Duration::from_secs(2), enter_rx)
            .await
            .unwrap()
            .unwrap();
        caller.abort();
        let _ = caller.await;
        let mut shutdown = Box::pin(app.shutdown());
        assert!(futures::poll!(shutdown.as_mut()).is_pending());
        release_tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), shutdown)
            .await
            .unwrap()
            .unwrap();
        assert!(control
            .runtime()
            .session(created.info.id)
            .is_none_or(|child| child.is_closed()));
        assert!(control.view(&root).collaboration.is_none());
        assert!(app.sessions.roots.read().unwrap().is_empty());
    }

    #[tokio::test]
    async fn cancelled_close_and_shutdown_callers_do_not_abandon_cleanup() {
        for shutdown in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let (app, project) = embedded(directory.path());
            let first = app.new_session(&project).await.unwrap();
            first.submit("hold").await.unwrap();
            first.history().await.unwrap();
            let second = app.new_session(&project).await.unwrap();
            let guard = app.sessions.lifecycle.lock().await;
            let mut operation: futures::future::BoxFuture<'_, Result<()>> = if shutdown {
                Box::pin(app.shutdown())
            } else {
                Box::pin(app.close_session(first.id()))
            };
            assert!(futures::poll!(operation.as_mut()).is_pending());
            drop(operation);
            drop(guard);

            tokio::time::timeout(Duration::from_secs(2), wait_closed(&first))
                .await
                .unwrap();
            if shutdown {
                tokio::time::timeout(Duration::from_secs(2), wait_closed(&second))
                    .await
                    .unwrap();
                assert!(app.new_session(&project).await.is_err());
            } else {
                assert!(!second.is_closed());
            }
            app.shutdown().await.unwrap();
            assert!(app.sessions.roots.read().unwrap().is_empty());
        }
    }

    async fn wait_closed(session: &Session) {
        let changes = session.changes();
        loop {
            let changed = changes.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if session.snapshot().phase == ash_core::SessionPhase::Closed {
                return;
            }
            changed.await;
        }
    }

    struct TestModels;
    impl ModelClient for TestModels {
        fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
            if request.context.current().unwrap().0.text() == "hold" {
                return Ok(Box::pin(futures::stream::pending()));
            }
            Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text("done".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }
    impl ModelCatalog for TestModels {
        fn choices(&self, _: &str) -> Vec<crate::ModelOption> {
            Vec::new()
        }
        fn resolve(&self, id: &str) -> Result<crate::ModelSelection> {
            Ok(crate::ModelSelection {
                name: id.into(),
                provider: "test".into(),
                protocol: "test".into(),
                context_window: 8192,
            })
        }
    }

    fn embedded(directory: &Path) -> (Arc<App>, Project) {
        let project = Project {
            directory: directory.into(),
            name: None,
        };
        let config = ash_agent::Agent::new(ash_core::ModelId::new("test"), Vec::new())
            .with_profile(ash_agent::Profile::builtin("default").unwrap())
            .unwrap()
            .config();
        let runtime = ash_agent::Runtime::new(
            Arc::new(TestModels),
            directory.join("journals"),
            |config, _| ash_agent::Agent::new(config.model.clone(), Vec::new()).configure(config),
        );
        let control = AgentControl::new(runtime, vec![config.clone()]).unwrap();
        (
            Arc::new(
                App::with_runtime(project.clone(), control, config, Arc::new(TestModels)).unwrap(),
            ),
            project,
        )
    }

    async fn loaded(directory: &Path) -> App {
        tokio::fs::write(
            directory.join("model.yaml"),
            "providers: {test: {api_key: test-key, models: {model: {protocol: openai}}}}\n",
        )
        .await
        .unwrap();
        App::load(AppConfig {
            data_dir: directory.into(),
            ..Default::default()
        })
        .await
        .unwrap()
    }

    #[test]
    fn cancelled_project_saves_keep_disk_and_memory_consistent() {
        use futures::FutureExt;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let directory = tempfile::tempdir().unwrap();
            let app = loaded(directory.path()).await;
            let project = app
                .create_project(directory.path().join("project"), Some("old".into()))
                .await
                .unwrap();

            for remove in [false, true] {
                let (started_tx, started_rx) = tokio::sync::oneshot::channel();
                let (release_tx, release_rx) = std::sync::mpsc::channel();
                let blocker = tokio::task::spawn_blocking(move || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                });
                started_rx.await.unwrap();

                // Queue the save behind the only blocking worker, then drop its caller.
                let pending = if remove {
                    app.remove_project(&project).now_or_never().is_none()
                } else {
                    app.rename_project(&project, Some("new".into()))
                        .now_or_never()
                        .is_none()
                };
                let locked = app.projects.try_lock().is_err();
                release_tx.send(()).unwrap();
                blocker.await.unwrap();

                let projects = app.projects().await;
                let saved: Vec<Project> = serde_json::from_slice(
                    &tokio::fs::read(directory.path().join("projects.json"))
                        .await
                        .unwrap(),
                )
                .unwrap();
                assert!(pending && locked);
                assert_eq!(projects, saved);
                if remove {
                    assert!(projects.is_empty());
                } else {
                    assert_eq!(projects[0].name.as_deref(), Some("new"));
                }
            }
        });
    }

    #[tokio::test]
    async fn failed_project_save_preserves_memory() {
        let directory = tempfile::tempdir().unwrap();
        let app = loaded(directory.path()).await;
        let project = app
            .create_project(directory.path().join("project"), Some("old".into()))
            .await
            .unwrap();
        let path = directory.path().join("projects.json");
        tokio::fs::remove_file(&path).await.unwrap();
        tokio::fs::create_dir(&path).await.unwrap();

        assert!(app
            .rename_project(&project, Some("new".into()))
            .await
            .is_err());
        assert_eq!(app.projects().await, [project]);
    }

    #[tokio::test]
    async fn foreign_actor_with_same_id_cannot_replace_or_fork_a_managed_root() {
        let directory = tempfile::tempdir().unwrap();
        let foreign_directory = tempfile::tempdir().unwrap();
        let (app, project) = embedded(directory.path());
        let original = app.new_session(&project).await.unwrap();
        let config = original.configuration().await.unwrap();
        let foreign_runtime = ash_agent::Runtime::new(
            Arc::new(TestModels),
            foreign_directory.path(),
            |config, _| ash_agent::Agent::new(config.model.clone(), Vec::new()).configure(config),
        );
        let foreign = foreign_runtime
            .start_at(&config, original.identity())
            .unwrap();
        foreign.history().await.unwrap();

        assert!(original.same_actor(&original.clone()));
        assert!(!original.same_actor(&foreign));
        app.attach_session(&project, original.clone())
            .await
            .unwrap();
        let attachment = app.attach_session(&project, foreign.clone()).await;
        let fork = app.fork_session(&foreign, None).await;
        app.shutdown().await.unwrap();
        let original_closed = original.is_closed();
        let foreign_closed = foreign.is_closed();
        foreign.close().await.unwrap();

        assert!(attachment.is_err());
        assert!(fork.is_err());
        assert!(original_closed);
        assert!(!foreign_closed);
    }

    #[tokio::test]
    async fn project_registration_creates_deduplicates_and_preserves_files() {
        let directory = tempfile::tempdir().unwrap();
        let app = loaded(directory.path()).await;
        let project = app
            .create_project(directory.path().join("new/child"), Some("first".into()))
            .await
            .unwrap();
        let duplicate = app
            .create_project(project.directory.join("."), Some("ignored".into()))
            .await
            .unwrap();
        assert_eq!(duplicate, project);
        assert_eq!(app.projects().await.len(), 1);
        let file = directory.path().join("file");
        tokio::fs::write(&file, "keep").await.unwrap();
        assert!(app.create_project(file.clone(), None).await.is_err());
        assert_eq!(tokio::fs::read_to_string(file).await.unwrap(), "keep");
        assert_eq!(app.projects().await.len(), 1);
        assert!(app.environments.lock().await.is_empty());
        let renamed = app
            .rename_project(&project, Some("renamed".into()))
            .await
            .unwrap();
        let restarted = loaded(directory.path()).await;
        assert_eq!(restarted.projects().await, [renamed]);
        app.remove_project(&project).await.unwrap();
        assert!(project.directory.is_dir());
    }

    #[tokio::test]
    async fn directory_aliases_share_one_execution_environment_and_active_root() {
        let directory = tempfile::tempdir().unwrap();
        let app = loaded(directory.path()).await;
        let project = app
            .create_project(directory.path().join("code"), None)
            .await
            .unwrap();
        let alias = Project {
            directory: project.directory.join("..").join("code"),
            name: Some("alias".into()),
        };
        assert_ne!(alias.directory, project.directory);
        let first = app.new_session(&project).await.unwrap();
        let second = app.new_session(&alias).await.unwrap();
        let resumed = app
            .resume_session(&alias, first.id())
            .await
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&first.snapshot(), &resumed.snapshot()));
        assert_eq!(app.environments.lock().await.len(), 1);
        app.shutdown().await.unwrap();
        assert!(second.is_closed());
    }

    #[tokio::test]
    async fn embedded_directory_aliases_use_the_same_environment_for_execution_and_listing() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join("code")).unwrap();
        let (app, alias) = embedded(&directory.path().join("code/.."));
        let project = Project {
            directory: directory.path().canonicalize().unwrap(),
            name: None,
        };
        assert_ne!(alias.directory, project.directory);
        assert_eq!(
            app.projects().await.as_slice(),
            std::slice::from_ref(&project)
        );
        let session = app.new_session(&alias).await.unwrap();
        session.submit("seed").await.unwrap().wait().await.unwrap();
        let resumed = app
            .resume_session(&project, session.id())
            .await
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&session.snapshot(), &resumed.snapshot()));
        let sessions = app.list_sessions(&project, None).await.unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, session.id());
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn listing_history_does_not_prepare_models_or_start_sessions() {
        let directory = tempfile::tempdir().unwrap();
        let app = loaded(directory.path()).await;
        let project = app
            .create_project(directory.path().join("code"), None)
            .await
            .unwrap();
        assert!(app.list_sessions(&project, None).await.unwrap().is_empty());
        assert!(app.environments.lock().await.is_empty());
        assert!(app.sessions.roots.read().unwrap().is_empty());
        tokio::fs::remove_dir(&project.directory).await.unwrap();
        assert!(app
            .resume_session(&project, SessionId::new())
            .await
            .is_err());
    }

    #[tokio::test]
    async fn concurrent_resume_reuses_the_active_writer_and_app_keeps_it_alive() {
        let directory = tempfile::tempdir().unwrap();
        let (app, project) = embedded(directory.path());
        let session = app.new_session(&project).await.unwrap();
        let id = session.id();
        session.submit("seed").await.unwrap().wait().await.unwrap();
        drop(session);
        let (first, second) = tokio::join!(
            app.resume_session(&project, id),
            app.resume_session(&project, id)
        );
        let first = first.unwrap().unwrap();
        let second = second.unwrap().unwrap();
        assert!(Arc::ptr_eq(&first.snapshot(), &second.snapshot()));
        app.close_session(id).await.unwrap();
        assert!(first.is_closed());
        let resumed = app.resume_session(&project, id).await.unwrap().unwrap();
        assert_eq!(
            resumed.history().await.unwrap().conversation.turns().len(),
            1
        );
        app.shutdown().await.unwrap();
        assert!(resumed.is_closed());
        assert!(app.new_session(&project).await.is_err());
    }

    #[tokio::test]
    async fn removing_navigation_does_not_stop_work_and_shutdown_closes_all_roots() {
        let directory = tempfile::tempdir().unwrap();
        let (app, project) = embedded(directory.path());
        let first = app.new_session(&project).await.unwrap();
        first.submit("hold").await.unwrap();
        first.history().await.unwrap();
        let second = app.new_session(&project).await.unwrap();
        app.remove_project(&project).await.unwrap();
        assert!(first.snapshot().phase.is_active());
        assert!(!first.is_closed() && !second.is_closed());
        app.shutdown().await.unwrap();
        assert!(first.is_closed() && second.is_closed());
        assert!(directory
            .path()
            .join("journals")
            .join(format!("{}.jsonl", first.id()))
            .is_file());
    }

    #[tokio::test]
    async fn dropping_app_closes_retained_active_roots_even_with_observers() {
        let directory = tempfile::tempdir().unwrap();
        let (app, project) = embedded(directory.path());
        let session = app.new_session(&project).await.unwrap();
        session.submit("hold").await.unwrap();
        session.history().await.unwrap();
        let changes = session.changes();
        drop(app);
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                let changed = changes.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if session.snapshot().phase == ash_core::SessionPhase::Closed {
                    break;
                }
                changed.await;
            }
        })
        .await
        .unwrap();
        assert!(session.is_closed());
    }

    #[tokio::test]
    async fn fork_is_retained_and_new_sessions_use_the_selected_model() {
        let directory = tempfile::tempdir().unwrap();
        let (app, project) = embedded(directory.path());
        let first = app.new_session(&project).await.unwrap();
        let turn = first.submit("seed").await.unwrap().wait().await.unwrap();
        app.select_model(&first, "other".into()).await.unwrap();
        let next = app.new_session(&project).await.unwrap();
        assert_eq!(next.configuration().await.unwrap().model.as_str(), "other");
        let fork = app
            .fork_session(&first, Some(turn.id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            fork.session.configuration().await.unwrap().model.as_str(),
            "other"
        );
        app.shutdown().await.unwrap();
        assert!(first.is_closed() && next.is_closed() && fork.session.is_closed());
    }

    #[tokio::test]
    async fn new_configuration_ignores_old_files_and_stores_selection_in_state() {
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let yaml = "model: test/second\nproviders:\n  test:\n    api_key: test-key\n    models:\n      second: {protocol: openai}\n      first: {protocol: openai}\n";
        let recent = r#"["test/second"]"#;
        std::fs::write(data.path().join("ash.yaml"), yaml).unwrap();
        std::fs::write(data.path().join("model.json"), recent).unwrap();
        std::fs::write(
            data.path().join("model.yaml"),
            yaml.strip_prefix("model: test/second\n").unwrap(),
        )
        .unwrap();
        assert!(!data.path().join("state.json").exists());
        let app = App::load(AppConfig {
            data_dir: data.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
        let project = app.create_project(work.path().into(), None).await.unwrap();
        let session = app.new_session(&project).await.unwrap();

        assert_eq!(
            session.configuration().await.unwrap().model.as_str(),
            "test/first"
        );
        let state = AppState::load(data.path()).unwrap();
        assert_eq!(state.model.as_deref(), Some("test/first"));
        assert_eq!(state.recent_models, ["test/first"]);
        assert_eq!(
            std::fs::read_to_string(data.path().join("ash.yaml")).unwrap(),
            yaml
        );
        assert_eq!(
            std::fs::read_to_string(data.path().join("model.json")).unwrap(),
            recent
        );
        assert!(data.path().join("state.json").exists());
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn model_switch_is_shared_by_new_sessions_and_remembered_after_restart() {
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let yaml = "providers:\n  test:\n    api_key: test-key\n    models:\n      first: {protocol: openai, context_window: 8192}\n      second: {protocol: openai, context_window: 16384}\n";
        std::fs::write(data.path().join("model.yaml"), yaml).unwrap();
        let options = AppConfig {
            data_dir: data.path().into(),
            ..Default::default()
        };
        let app = App::load(options.clone()).await.unwrap();
        let project = app.create_project(work.path().into(), None).await.unwrap();
        let original = app.new_session(&project).await.unwrap();
        let changed = app
            .select_model(&original, "test/second".into())
            .await
            .unwrap();
        assert!(changed.warning.is_none());

        let next = app.new_session(&project).await.unwrap();
        let config = next.configuration().await.unwrap();
        assert_eq!(config.model.as_str(), "test/second");
        assert_eq!(config.max_context_tokens, 16384);
        let another_project = app
            .create_project(work.path().join("another"), None)
            .await
            .unwrap();
        let another = app.new_session(&another_project).await.unwrap();
        assert_eq!(
            another.configuration().await.unwrap().model.as_str(),
            "test/second"
        );
        app.shutdown().await.unwrap();

        let reopened = App::load(options.clone()).await.unwrap();
        let session = reopened.new_session(&project).await.unwrap();
        assert_eq!(
            session.configuration().await.unwrap().model.as_str(),
            "test/second"
        );
        reopened.shutdown().await.unwrap();
        assert_eq!(
            std::fs::read_to_string(data.path().join("model.yaml")).unwrap(),
            yaml
        );

        let overridden = App::load(AppConfig {
            model: Some("test/first".into()),
            ..options
        })
        .await
        .unwrap();
        let session = overridden.new_session(&project).await.unwrap();
        assert_eq!(
            session.configuration().await.unwrap().model.as_str(),
            "test/first"
        );
        overridden.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn rejected_model_switch_preserves_the_remembered_default() {
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let app = loaded(data.path()).await;
        let project = app.create_project(work.path().into(), None).await.unwrap();
        let session = app.new_session(&project).await.unwrap();
        let path = data.path().join("state.json");
        let remembered = std::fs::read(&path).unwrap();

        assert!(app
            .select_model(&session, "test/missing".into())
            .await
            .is_err());

        assert_eq!(std::fs::read(path).unwrap(), remembered);
        let next = app.new_session(&project).await.unwrap();
        assert_eq!(
            next.configuration().await.unwrap().model.as_str(),
            "test/model"
        );
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn cancelled_switch_caller_does_not_abandon_preferences_or_use_a_stale_default() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("model.yaml"),
            "providers: {test: {api_key: test-key, models: {first: {protocol: openai}, other: {protocol: openai}}}}\n",
        ).unwrap();
        let app = App::load(AppConfig {
            data_dir: directory.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
        let project = app
            .create_project(directory.path().into(), None)
            .await
            .unwrap();
        let session = app.new_session(&project).await.unwrap();
        let guard = app.sessions.lifecycle.lock().await;
        let mut switch = Box::pin(app.select_model(&session, "test/other".into()));
        assert!(futures::poll!(switch.as_mut()).is_pending());
        drop(switch);
        drop(guard);

        let next = app.new_session(&project).await.unwrap();
        assert_eq!(
            session.configuration().await.unwrap().model.as_str(),
            "test/other"
        );
        assert_eq!(
            next.configuration().await.unwrap().model.as_str(),
            "test/other"
        );
        assert_eq!(app.state.snapshot().model.as_deref(), Some("test/other"));
        assert_eq!(
            AppState::load(directory.path()).unwrap().model.as_deref(),
            Some("test/other")
        );
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn resume_with_removed_model_uses_first_model_and_preserves_history() {
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        std::fs::write(
            data.path().join("model.yaml"),
            "providers:\n  a:\n    api_key: test-key\n    models: {first: {protocol: openai, context_window: 8192}}\n  b:\n    api_key: test-key\n    models: {default: {protocol: openai, context_window: 16384}}\n",
        )
        .unwrap();
        std::fs::write(data.path().join("state.json"), r#"{"model":"b/default"}"#).unwrap();
        let project = Project {
            directory: work.path().canonicalize().unwrap(),
            name: None,
        };
        let config = ash_agent::Agent::new(ash_core::ModelId::new("gateway/ds"), Vec::new())
            .with_profile(ash_agent::Profile::builtin("default").unwrap())
            .unwrap()
            .config();
        let runtime = ash_agent::Runtime::new(
            Arc::new(TestModels),
            workspace_session_directory(data.path(), &project.directory).unwrap(),
            |config, _| ash_agent::Agent::new(config.model.clone(), Vec::new()).configure(config),
        );
        let saved = runtime.start_async(&config).await.unwrap();
        saved.submit("seed").await.unwrap().wait().await.unwrap();
        let id = saved.id();
        saved.close().await.unwrap();

        let app = App::load(AppConfig {
            data_dir: data.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
        let resumed = app.resume_session(&project, id).await.unwrap().unwrap();
        let restored = resumed.configuration().await.unwrap();
        assert_eq!(restored.model.as_str(), "a/first");
        assert_eq!(restored.max_context_tokens, 8192);
        assert_eq!(resumed.id(), id);
        assert_eq!(resumed.snapshot().stats.turns, 1);
        assert_eq!(app.current_model(), "b/default");
        app.close_session(id).await.unwrap();
        let reopened = app.resume_session(&project, id).await.unwrap().unwrap();
        assert_eq!(
            reopened.configuration().await.unwrap().model.as_str(),
            "a/first"
        );
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn resume_only_requires_saved_model_credentials() {
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        std::fs::write(
            data.path().join("model.yaml"),
            r#"
providers:
  a-unavailable:
    api_key: '{env:ASH_TEST_MISSING_DEFAULT_KEY_141DA69F}'
    models: {model: {protocol: openai}}
  saved:
    api_key: test-key
    models: {model: {protocol: openai}}
"#,
        )
        .unwrap();
        let project = Project {
            directory: work.path().canonicalize().unwrap(),
            name: None,
        };
        let config = ash_agent::Agent::new(ash_core::ModelId::new("saved/model"), Vec::new())
            .with_profile(ash_agent::Profile::builtin("default").unwrap())
            .unwrap()
            .config();
        let runtime = ash_agent::Runtime::new(
            Arc::new(TestModels),
            workspace_session_directory(data.path(), &project.directory).unwrap(),
            |config, _| ash_agent::Agent::new(config.model.clone(), Vec::new()).configure(config),
        );
        let saved = runtime.start_async(&config).await.unwrap();
        saved.submit("seed").await.unwrap().wait().await.unwrap();
        let id = saved.id();
        saved.close().await.unwrap();

        let app = App::load(AppConfig {
            data_dir: data.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
        let resumed = app.resume_session(&project, id).await;
        let new_session = app.new_session(&project).await;
        app.shutdown().await.unwrap();

        let resumed = resumed.unwrap().unwrap();
        assert_eq!(resumed.id(), id);
        assert_eq!(resumed.snapshot().stats.turns, 1);
        assert!(
            new_session.is_err(),
            "new sessions still require default credentials"
        );
    }

    #[tokio::test]
    async fn removed_models_do_not_block_child_restoration_forks_or_new_sessions() {
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let project = Project {
            directory: work.path().canonicalize().unwrap(),
            name: None,
        };
        let config = ash_agent::Agent::new(ash_core::ModelId::new("removed/model"), Vec::new())
            .with_profile(ash_agent::Profile::builtin("default").unwrap())
            .unwrap()
            .config();
        let runtime = ash_agent::Runtime::new(
            Arc::new(TestModels),
            workspace_session_directory(data.path(), &project.directory).unwrap(),
            |config, _| ash_agent::Agent::new(config.model.clone(), Vec::new()).configure(config),
        );
        let control = AgentControl::new(runtime, vec![config.clone()]).unwrap();
        let root = control.runtime().start_async(&config).await.unwrap();
        root.submit("first").await.unwrap().wait().await.unwrap();
        let second = root.submit("second").await.unwrap().wait().await.unwrap();
        let context = ash_core::ToolContext {
            identity: root.identity(),
            cancellation: ash_core::CancellationToken::new(),
            deadline: None,
        };
        let created = control
            .create(
                context.clone(),
                ash_collab::AgentArgs {
                    profile: "default".into(),
                    prompt: None,
                },
            )
            .await
            .unwrap();
        let child = control
            .child_session(root.identity(), created.info.id)
            .unwrap();
        child
            .submit("child history")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        root.close().await.unwrap();
        control.close(root.id()).await.unwrap();
        drop(control);

        std::fs::write(
            data.path().join("model.yaml"),
            "providers: {removed: {models: {}}, new: {api_key: test-key, models: {model: {protocol: openai, context_window: 8192}}}}",
        )
        .unwrap();
        std::fs::write(
            data.path().join("state.json"),
            r#"{"model":"removed/model","recent_models":["removed/model"]}"#,
        )
        .unwrap();
        let app = App::load(AppConfig {
            data_dir: data.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
        let resumed = app
            .resume_session(&project, root.id())
            .await
            .unwrap()
            .unwrap();
        let environment = app.environment(&project).await.unwrap();
        let restored_child = environment
            .control
            .child_session(resumed.identity(), child.id())
            .unwrap();
        assert_eq!(resumed.snapshot().stats.turns, 2);
        assert_eq!(restored_child.snapshot().stats.turns, 1);
        assert_eq!(app.catalog().choices(&app.current_model()).len(), 1);

        // Fork/undo must also reconcile their source configuration, independently of resume.
        resumed
            .set_model(ash_core::ModelId::new("removed/source"), 1024)
            .await
            .unwrap();
        let fork = app
            .fork_session(&resumed, Some(second.id))
            .await
            .unwrap()
            .unwrap();
        let undo = app.fork_session(&resumed, None).await.unwrap().unwrap();
        assert_eq!(fork.session.snapshot().stats.turns, 1);
        assert_eq!(undo.session.snapshot().stats.turns, 1);
        app.state.remember("removed/default".into()).await.unwrap();
        let next = app.new_session(&project).await.unwrap();
        let created = environment
            .control
            .create(
                context,
                ash_collab::AgentArgs {
                    profile: "default".into(),
                    prompt: None,
                },
            )
            .await
            .unwrap();
        let new_child = environment
            .control
            .child_session(resumed.identity(), created.info.id)
            .unwrap();
        for session in [
            &restored_child,
            &fork.session,
            &undo.session,
            &next,
            &new_child,
        ] {
            let config = session.configuration().await.unwrap();
            assert_eq!(config.model.as_str(), "new/model");
            assert_eq!(config.max_context_tokens, 8192);
        }
        assert_eq!(
            AppState::load(data.path()).unwrap().model.as_deref(),
            Some("new/model")
        );
        app.shutdown().await.unwrap();
    }
}
