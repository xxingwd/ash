use std::{
    collections::HashMap,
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
use tokio::sync::Mutex;

use crate::{
    canonical_working_dir,
    models::Catalog,
    project::{build_environment, Environment},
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
    default_model: String,
    catalog: Arc<dyn ModelCatalog>,
    projects: Mutex<Vec<Project>>,
    environments: Mutex<HashMap<PathBuf, Arc<Environment>>>,
    roots: RwLock<HashMap<SessionId, ManagedSession>>,
    lifecycle: Mutex<()>,
    stopping: AtomicBool,
}

impl Drop for App {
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
        let (models, default_model, recent, projects) = tokio::task::spawn_blocking(move || {
            let (models, selected, recent) = Models::load(&options)?;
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
            Ok::<_, anyhow::Error>((models, selected, recent, projects))
        })
        .await??;
        let catalog = Arc::new(Catalog {
            models: models.clone(),
            recent: Arc::new(Mutex::new(())),
            values: Arc::new(RwLock::new(recent)),
            data_dir: config.data_dir.clone(),
        });
        Ok(Self {
            config,
            models: Some(models),
            default_model,
            catalog,
            projects: Mutex::new(projects),
            environments: Mutex::new(HashMap::new()),
            roots: RwLock::new(HashMap::new()),
            lifecycle: Mutex::new(()),
            stopping: AtomicBool::new(false),
        })
    }

    /// Embed an already assembled runtime, including custom model clients.
    pub fn with_runtime(
        project: Project,
        control: AgentControl,
        config: AgentConfig,
        catalog: Arc<dyn ModelCatalog>,
    ) -> Self {
        Self {
            config: AppConfig {
                data_dir: control.runtime().session_directory(),
                ..Default::default()
            },
            models: None,
            default_model: config.model.as_str().into(),
            catalog,
            projects: Mutex::new(vec![project.clone()]),
            environments: Mutex::new(HashMap::from([(
                project.directory,
                Arc::new(Environment { control, config }),
            )])),
            roots: RwLock::new(HashMap::new()),
            lifecycle: Mutex::new(()),
            stopping: AtomicBool::new(false),
        }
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
        self.require_open()?;
        let directory = tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&directory).with_context(|| {
                format!("cannot create project directory: {}", directory.display())
            })?;
            canonical_working_dir(directory)
        })
        .await??;
        let mut projects = self.projects.lock().await;
        if let Some(project) = projects
            .iter()
            .find(|project| project.directory == directory)
        {
            return Ok(project.clone());
        }
        let project = Project { directory, name };
        let mut candidate = projects.clone();
        candidate.push(project.clone());
        self.save_projects(&candidate).await?;
        *projects = candidate;
        Ok(project)
    }

    pub async fn rename_project(&self, project: &Project, name: Option<String>) -> Result<Project> {
        let mut projects = self.projects.lock().await;
        let mut candidate = projects.clone();
        let entry = candidate
            .iter_mut()
            .find(|entry| entry.directory == project.directory)
            .context("project is not registered")?;
        entry.name = name;
        let renamed = entry.clone();
        self.save_projects(&candidate).await?;
        *projects = candidate;
        Ok(renamed)
    }

    /// Remove navigation only. Code, history and active sessions retain their lifetimes.
    pub async fn remove_project(&self, project: &Project) -> Result<()> {
        let mut projects = self.projects.lock().await;
        let candidate = projects
            .iter()
            .filter(|entry| entry.directory != project.directory)
            .cloned()
            .collect::<Vec<_>>();
        self.save_projects(&candidate).await?;
        *projects = candidate;
        Ok(())
    }

    async fn save_projects(&self, projects: &[Project]) -> Result<()> {
        let bytes = serde_json::to_vec(projects)?;
        let directory = self.config.data_dir.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            use std::io::Write;
            std::fs::create_dir_all(&directory)?;
            let mut file = tempfile::NamedTempFile::new_in(&directory)?;
            file.write_all(&bytes)?;
            file.as_file().sync_all()?;
            file.persist(directory.join("projects.json"))?;
            std::fs::File::open(directory)?.sync_all()?;
            Ok(())
        })
        .await??;
        Ok(())
    }

    async fn environment(&self, project: &Project) -> Result<Arc<Environment>> {
        let mut environments = self.environments.lock().await;
        if let Some(environment) = environments.get(&project.directory) {
            anyhow::ensure!(
                tokio::fs::metadata(&project.directory).await?.is_dir(),
                "project directory is not a directory"
            );
            return Ok(environment.clone());
        }
        let config = self.config.clone();
        let project = project.clone();
        let models = self
            .models
            .clone()
            .context("embedded application has no environment for this project")?;
        let model = self.default_model.clone();
        let directory = project.directory.clone();
        let environment = Arc::new(
            tokio::task::spawn_blocking(move || {
                build_environment(&config, models, &model, &project)
            })
            .await??,
        );
        environments.insert(directory, environment.clone());
        Ok(environment)
    }

    pub async fn new_session(&self, project: &Project) -> Result<Session> {
        let _guard = self.lifecycle.lock().await;
        self.require_open()?;
        let environment = self.environment(project).await?;
        let session = environment
            .control
            .runtime()
            .start_async(&environment.config)
            .await?;
        self.retain(project, session.clone(), environment.control.clone());
        if let Err(error) = self
            .catalog
            .remember(environment.config.model.as_str().into())
            .await
        {
            tracing::warn!(%error, "cannot save recent models");
        }
        Ok(session)
    }

    /// Reuse an active root instead of opening another persistence writer.
    pub async fn resume_session(
        &self,
        project: &Project,
        id: SessionId,
    ) -> Result<Option<Session>> {
        let _guard = self.lifecycle.lock().await;
        self.require_open()?;
        if let Some(session) = self
            .roots
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(&id)
        {
            anyhow::ensure!(
                session.directory == project.directory,
                "session belongs to another project"
            );
            if !session.session.is_closed() {
                return Ok(Some(session.session.clone()));
            }
        }
        let environment = self.environment(project).await?;
        let Some(session) = environment.control.runtime().resume(id).await? else {
            return Ok(None);
        };
        self.retain(project, session.clone(), environment.control.clone());
        Ok(Some(session))
    }

    pub async fn fork_session(
        &self,
        session: &Session,
        turn: Option<TurnId>,
    ) -> Result<Option<ForkedSession>> {
        let _guard = self.lifecycle.lock().await;
        self.require_open()?;
        let (control, project) = {
            let roots = self.roots.read().unwrap_or_else(|error| error.into_inner());
            let root = roots
                .get(&session.id())
                .context("session is not managed by this application")?;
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
            self.retain(&project, fork.session.clone(), control);
        }
        Ok(fork)
    }

    /// Retain a root created by an embedding application's registered runtime.
    pub async fn attach_session(&self, project: &Project, session: Session) -> Result<()> {
        let _guard = self.lifecycle.lock().await;
        self.require_open()?;
        anyhow::ensure!(
            session.identity().is_root(),
            "only root sessions are managed by App"
        );
        let environment = self.environment(project).await?;
        anyhow::ensure!(
            environment
                .control
                .runtime()
                .session(session.id())
                .is_some(),
            "session belongs to another runtime"
        );
        self.retain(project, session, environment.control.clone());
        Ok(())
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

    pub fn view(&self, session: &Session) -> SessionView {
        self.roots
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

    pub async fn drain(&self, session: &Session) -> Result<()> {
        let control = self
            .roots
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(&session.id())
            .map(|root| root.control.clone())
            .context("session is not managed")?;
        control.drain(session).await?;
        Ok(())
    }

    pub async fn select_model(&self, session: &Session, id: String) -> Result<crate::ModelChange> {
        let selected = self.catalog.resolve(&id)?;
        session
            .set_model(ash_core::ModelId::new(id.clone()), selected.context_window)
            .await?;
        let warning = self
            .catalog
            .remember(id)
            .await
            .err()
            .map(|error| format!("Model switched, but cannot save recent models: {error}"));
        Ok(crate::ModelChange { selected, warning })
    }

    /// Read metadata without creating actors, tools or model connections.
    pub async fn list_sessions(
        &self,
        project: &Project,
        excluded: Option<SessionId>,
    ) -> Result<Vec<SessionSummary>> {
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
        let _guard = self.lifecycle.lock().await;
        self.close_root(id).await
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

    /// Stop new roots and close all retained trees, including unselected sessions.
    pub async fn shutdown(&self) -> Result<()> {
        self.stopping.store(true, Ordering::Release);
        let _guard = self.lifecycle.lock().await;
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

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, StopReason};
    use std::path::Path;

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
        fn remember(&self, _: String) -> futures::future::BoxFuture<'static, Result<()>> {
            Box::pin(async { Ok(()) })
        }
    }

    fn embedded(directory: &Path) -> (Arc<App>, Project) {
        let project = Project {
            directory: directory.canonicalize().unwrap(),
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
            Arc::new(App::with_runtime(
                project.clone(),
                control,
                config,
                Arc::new(TestModels),
            )),
            project,
        )
    }

    async fn loaded(directory: &Path) -> App {
        tokio::fs::write(
            directory.join("ash.yaml"),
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
    async fn listing_history_does_not_prepare_models_or_start_sessions() {
        let directory = tempfile::tempdir().unwrap();
        let app = loaded(directory.path()).await;
        let project = app
            .create_project(directory.path().join("code"), None)
            .await
            .unwrap();
        assert!(app.list_sessions(&project, None).await.unwrap().is_empty());
        assert!(app.environments.lock().await.is_empty());
        assert!(app.roots.read().unwrap().is_empty());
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
    async fn fork_is_retained_and_new_sessions_use_application_defaults() {
        let directory = tempfile::tempdir().unwrap();
        let (app, project) = embedded(directory.path());
        let first = app.new_session(&project).await.unwrap();
        let turn = first.submit("seed").await.unwrap().wait().await.unwrap();
        app.select_model(&first, "other".into()).await.unwrap();
        let next = app.new_session(&project).await.unwrap();
        assert_eq!(next.configuration().await.unwrap().model.as_str(), "test");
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
}
