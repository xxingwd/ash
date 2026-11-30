use crate::{
    domain::BranchAction,
    harness::Resources,
    runtime::{Command, Queued, Runtime},
    storage::{Result, Store},
    AppConfig, BranchChange, Harness, Models, Observer, Project, Scope, SessionArchiveTarget,
    SessionView,
};
use ash_core::{
    AppError, AshError, BranchId, Input, Item, ItemId, ProjectId, SessionId, Turn, TurnCursor,
    TurnId,
};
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

pub struct App {
    pub(crate) terminals: crate::terminal::Terminals,
    instance_id: uuid::Uuid,
    config: Arc<AppConfig>,
    sender: mpsc::Sender<Queued>,
    control: mpsc::Sender<Queued>,
    bytes: Arc<Semaphore>,
    closing: AtomicBool,
    executor: Handle,
    task: Mutex<Option<JoinHandle<Result<()>>>>,
}
impl App {
    pub async fn load(config: AppConfig) -> Result<Self> {
        let options = config.clone();
        let models = tokio::task::spawn_blocking(move || Models::load(&options))
            .await
            .map_err(|e| AshError::Config(e.into()))?
            .map_err(|e| AshError::Config(e.into()))?;
        Self::open(config, models).await
    }
    /// Open the same persistent host with explicitly supplied external model capabilities.
    pub async fn open(config: AppConfig, models: Arc<Models>) -> Result<Self> {
        Self::open_with_harness(config, models, Harness::default()).await
    }

    /// Open the persistent host with explicitly supplied runtime capabilities.
    /// Definitions are durable AgentConfig snapshots; injected resources are not persisted.
    pub async fn open_with_harness(
        config: AppConfig,
        models: Arc<Models>,
        harness: Harness,
    ) -> Result<Self> {
        let store = Store::open(&config.data_dir).await?;
        let config = Arc::new(config);
        let selected = models
            .select(
                config.model.as_deref(),
                store.preference("model".into()).await?.as_deref(),
            )
            .map_err(|e| AshError::Config(e.into()))?;
        if config.model.is_some() {
            store
                .set_preference("model".into(), selected.clone())
                .await?;
        }
        let (sender, receiver) = mpsc::channel(128);
        let (control, controls) = mpsc::channel(16);
        let bytes = Arc::new(Semaphore::new(16 * 1024 * 1024));
        let resources = Arc::new(Resources::new(
            config.clone(),
            sender.downgrade(),
            bytes.clone(),
            harness,
        ));
        let runtime = Runtime::new(store, resources, selected, models);
        let executor = Handle::current();
        let task = executor.spawn(runtime.run(receiver, controls));
        Ok(Self {
            terminals: crate::terminal::Terminals::new(&std::fs::canonicalize(&config.data_dir)?),
            instance_id: uuid::Uuid::new_v4(),
            config,
            sender,
            control,
            bytes,
            closing: AtomicBool::new(false),
            executor,
            task: Mutex::new(Some(task)),
        })
    }
    pub fn data_directory(&self) -> &Path {
        &self.config.data_dir
    }
    pub fn instance_id(&self) -> uuid::Uuid {
        self.instance_id
    }
    pub(crate) async fn call<T>(
        &self,
        control: bool,
        weight: usize,
        build: impl FnOnce(oneshot::Sender<Result<T>>) -> Command,
    ) -> Result<T> {
        if self.closing.load(Ordering::Acquire) {
            return Err(AppError::StorageUnavailable.into());
        }
        request(
            if control { &self.control } else { &self.sender },
            &self.bytes,
            weight,
            build,
        )
        .await
    }
    pub async fn projects(&self) -> Result<Vec<Project>> {
        self.call(false, 0, |reply| Command::Projects { reply })
            .await
    }
    /// Look up a registered workspace by its canonical directory, without filesystem I/O.
    /// Unlike the navigation list, this includes workspaces owned by live Bots.
    pub async fn registered_workspace(&self, directory: PathBuf) -> Result<Project> {
        self.call(false, directory.as_os_str().len(), |reply| {
            Command::RegisteredWorkspace { directory, reply }
        })
        .await
    }
    pub async fn create_project(
        &self,
        directory: PathBuf,
        name: Option<String>,
    ) -> Result<Project> {
        let directory = tokio::task::spawn_blocking(move || {
            crate::project::canonical_working_dir(directory).map_err(|e| AshError::Config(e.into()))
        })
        .await
        .map_err(|e| AshError::Config(e.into()))??;
        let weight = directory.as_os_str().len() + name.as_ref().map_or(0, String::len);
        self.call(false, weight, |reply| Command::RegisterProject {
            directory,
            name,
            reply,
        })
        .await
    }
    pub async fn update_project(
        &self,
        id: ProjectId,
        name: Option<String>,
        archived: bool,
    ) -> Result<Project> {
        self.call(false, name.as_ref().map_or(0, String::len), |reply| {
            Command::UpdateProject {
                id,
                name,
                archived,
                reply,
            }
        })
        .await
    }
    /// Move an active project before another active project, or to the end.
    pub async fn reorder_project(
        &self,
        id: ProjectId,
        before_project_id: Option<ProjectId>,
    ) -> Result<()> {
        self.call(false, 0, |reply| Command::ReorderProject {
            id,
            before_project_id,
            reply,
        })
        .await
    }
    pub async fn sessions(
        &self,
        project_id: Option<ProjectId>,
        root_id: Option<SessionId>,
    ) -> Result<Vec<SessionView>> {
        self.call(false, 0, |reply| Command::Sessions {
            project_id,
            root_id,
            reply,
        })
        .await
    }
    pub async fn create_session(
        &self,
        id: SessionId,
        project_id: ProjectId,
        profile: Option<String>,
        model: Option<String>,
    ) -> Result<()> {
        let weight =
            profile.as_ref().map_or(0, String::len) + model.as_ref().map_or(0, String::len);
        self.call(false, weight, |reply| Command::CreateSession {
            id,
            project_id,
            profile,
            model,
            reply,
        })
        .await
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
        input.validate()?;
        let bytes = input.byte_len().saturating_add(model.len());
        self.call(false, bytes, |reply| Command::StartSession {
            id,
            project_id,
            model,
            item_id,
            input,
            reply,
        })
        .await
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
        self.create_configured_session(id, project_id, config, None)
            .await
    }

    /// Fix a registered resource Project as the execution workspace, independently
    /// of product ownership. This trusted API does not grant cross-Session authority.
    pub async fn create_session_in_workspace(
        &self,
        id: SessionId,
        project_id: ProjectId,
        config: ash_agent::AgentConfig,
        workspace: ProjectId,
    ) -> Result<()> {
        self.create_configured_session(id, project_id, config, Some(workspace))
            .await
    }

    async fn create_configured_session(
        &self,
        id: SessionId,
        project_id: ProjectId,
        mut config: ash_agent::AgentConfig,
        workspace: Option<ProjectId>,
    ) -> Result<()> {
        config.profile = config
            .profile
            .take()
            .map(ash_agent::Profile::validate_configuration)
            .transpose()?;
        let weight = serde_json::to_vec(&config)
            .map_err(|error| AshError::Config(error.into()))?
            .len();
        if let Some(workspace) = workspace {
            let project = self
                .call(false, weight, |reply| Command::PrepareConfiguredWorkspace {
                    id,
                    project_id,
                    config: config.clone(),
                    workspace,
                    reply,
                })
                .await?;
            let Some(project) = project else {
                return Ok(());
            };
            crate::workspace::preflight(project.directory).await?;
        }
        self.call(false, weight, |reply| Command::CreateConfiguredSession {
            id,
            project_id,
            config,
            workspace,
            reply,
        })
        .await
    }

    /// Inspect the fixed workspace reference without resolving files or enabling work.
    /// The Session's project_id remains its product/list/subscription ownership.
    pub async fn workspace(&self, session: SessionId) -> Result<Project> {
        self.call(false, 0, |reply| Command::Workspace { session, reply })
            .await
    }

    pub async fn session(&self, id: SessionId) -> Result<SessionView> {
        self.call(false, 0, |reply| Command::Session { id, reply })
            .await
    }
    /// Stop and permanently delete a session and its child agents.
    pub async fn delete_session(
        &self,
        session_id: SessionId,
        expected_revision: u64,
    ) -> Result<()> {
        self.call(true, 0, |reply| Command::DeleteSession {
            session_id,
            expected_revision,
            reply,
        })
        .await
    }
    /// Read-only diagnostics, independent of the selected execution branch.
    pub async fn debug_turns(
        &self,
        session_id: SessionId,
        branch_id: Option<BranchId>,
        before: Option<TurnId>,
    ) -> Result<crate::DebugTurnPage> {
        self.call(false, 0, |reply| Command::DebugTurns {
            session_id,
            branch_id,
            before,
            reply,
        })
        .await
    }
    pub async fn debug_items(
        &self,
        session_id: SessionId,
        branch_id: Option<BranchId>,
        turn_id: TurnId,
        position: crate::ItemPosition,
    ) -> Result<crate::ItemPage> {
        self.call(false, 0, |reply| Command::DebugItems {
            session_id,
            branch_id,
            turn_id,
            position,
            reply,
        })
        .await
    }
    pub async fn debug_item_detail(
        &self,
        session_id: SessionId,
        branch_id: Option<BranchId>,
        item_id: ItemId,
    ) -> Result<crate::ItemDetail> {
        self.call(false, 0, |reply| Command::DebugItemDetail {
            session_id,
            branch_id,
            item_id,
            reply,
        })
        .await
    }
    /// Trusted Rust access to canonical facts; transport DTOs use filtered reads.
    pub async fn item(&self, id: ItemId) -> Result<Arc<Item>> {
        self.call(false, 0, |reply| Command::Item { id, reply })
            .await
    }
    pub async fn turn(&self, id: TurnId) -> Result<Turn> {
        self.call(false, 0, |reply| Command::Turn { id, reply })
            .await
    }
    pub async fn public_item(
        &self,
        session_id: SessionId,
        item_id: ItemId,
    ) -> Result<crate::ItemDetail> {
        self.call(false, 0, |reply| Command::PublicItem {
            session_id,
            item_id,
            reply,
        })
        .await
    }
    /// Read requested durable message content, without fetching other item details.
    pub async fn confirmed_text(
        &self,
        turn_id: TurnId,
        item_ids: Vec<ItemId>,
    ) -> Result<Vec<(ItemId, String)>> {
        self.call(false, 0, |reply| Command::ConfirmedText {
            turn_id,
            item_ids,
            reply,
        })
        .await
    }
    pub async fn item_image(
        &self,
        session_id: SessionId,
        item_id: ItemId,
        content_index: u64,
    ) -> Result<crate::Attachment> {
        self.call(false, 0, |reply| Command::Attachment {
            session_id,
            item_id,
            content_index,
            reply,
        })
        .await
    }
    pub async fn read(
        &self,
        observer: u64,
        registration: u64,
        request_id: String,
        request: crate::ReadRequest,
    ) -> Result<()> {
        self.call(false, request_id.len(), |reply| Command::Read {
            observer,
            registration,
            request_id,
            request,
            reply,
        })
        .await
    }
    pub async fn cancel_read(
        &self,
        observer: u64,
        registration: u64,
        request_id: String,
    ) -> Result<()> {
        self.call(true, request_id.len(), |reply| Command::CancelRead {
            observer,
            registration,
            request_id,
            reply,
        })
        .await
    }
    pub async fn release_range(
        &self,
        observer: u64,
        registration: u64,
        range_id: String,
    ) -> Result<()> {
        self.call(true, range_id.len(), |reply| Command::ReleaseRange {
            observer,
            registration,
            range_id,
            reply,
        })
        .await
    }
    pub async fn inputs(
        &self,
        session_id: SessionId,
        input_ids: Vec<ItemId>,
    ) -> Result<Vec<crate::ItemOverview>> {
        if input_ids.is_empty() || input_ids.len() > 32 {
            return Err(AppError::Conflict.into());
        }
        self.call(
            false,
            input_ids.len() * std::mem::size_of::<ItemId>(),
            |reply| Command::Inputs {
                session_id,
                input_ids,
                reply,
            },
        )
        .await
    }
    /// Queue an independent task, starting it when the Agent is idle.
    pub async fn followup(
        &self,
        branch_id: BranchId,
        item_id: ItemId,
        input: Input,
        in_reply_to: Option<ItemId>,
    ) -> Result<()> {
        self.submit(
            branch_id,
            item_id,
            input,
            in_reply_to,
            ash_core::InputMode::Followup,
        )
        .await
    }
    /// Supply input at the next model request, or start an idle Agent.
    pub async fn steer(
        &self,
        branch_id: BranchId,
        item_id: ItemId,
        input: Input,
        in_reply_to: Option<ItemId>,
    ) -> Result<()> {
        self.submit(
            branch_id,
            item_id,
            input,
            in_reply_to,
            ash_core::InputMode::Steer,
        )
        .await
    }
    /// Supply background information without starting an idle Agent.
    pub async fn inject(
        &self,
        branch_id: BranchId,
        item_id: ItemId,
        input: Input,
        in_reply_to: Option<ItemId>,
    ) -> Result<()> {
        self.submit(
            branch_id,
            item_id,
            input,
            in_reply_to,
            ash_core::InputMode::Inject,
        )
        .await
    }
    async fn submit(
        &self,
        branch_id: BranchId,
        item_id: ItemId,
        input: Input,
        in_reply_to: Option<ItemId>,
        mode: ash_core::InputMode,
    ) -> Result<()> {
        let bytes = input.byte_len();
        input.validate()?;
        self.call(false, bytes, |reply| Command::Send {
            branch_id,
            item_id,
            input,
            in_reply_to,
            mode,
            reply,
        })
        .await
    }
    /// Apply a queued user task to this specific execution without resubmitting it.
    pub async fn promote_input(
        &self,
        branch_id: BranchId,
        item_id: ItemId,
        turn_id: TurnId,
    ) -> Result<()> {
        self.call(false, 0, |reply| Command::PromoteInput {
            branch_id,
            item_id,
            turn_id,
            reply,
        })
        .await
    }
    pub async fn read_session(&self, id: SessionId) -> Result<crate::Snapshot> {
        self.call(false, 0, |reply| Command::ReadSession { id, reply })
            .await
    }
    /// Explicit complete selected history for export and non-interactive consumers.
    pub async fn export_history(&self, session_id: SessionId) -> Result<Vec<(Turn, Vec<Item>)>> {
        self.call(false, 0, |reply| Command::ExportHistory {
            session_id,
            reply,
        })
        .await
    }
    pub async fn copy_session(&self, source: SessionId, destination: SessionId) -> Result<()> {
        self.call(false, 0, |reply| Command::CopySession {
            source,
            destination,
            reply,
        })
        .await
    }
    async fn change_branch(
        &self,
        session_id: SessionId,
        expected_revision: u64,
        action: BranchAction,
    ) -> Result<BranchChange> {
        self.call(true, 0, |reply| Command::Branch {
            session_id,
            expected_revision,
            action,
            reply,
        })
        .await
    }
    pub async fn fork(
        &self,
        session_id: SessionId,
        branch_id: BranchId,
        after: Option<TurnCursor>,
        revision: u64,
    ) -> Result<BranchChange> {
        self.change_branch(
            session_id,
            revision,
            BranchAction::Fork { branch_id, after },
        )
        .await
    }
    pub async fn regenerate(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        branch_id: BranchId,
        input_item_id: ItemId,
        revision: u64,
    ) -> Result<BranchChange> {
        self.change_branch(
            session_id,
            revision,
            BranchAction::Regenerate {
                turn_id,
                branch_id,
                input_item_id,
            },
        )
        .await
    }
    pub async fn edit(
        &self,
        session_id: SessionId,
        item_id: ItemId,
        branch_id: BranchId,
        revision: u64,
    ) -> Result<BranchChange> {
        self.change_branch(
            session_id,
            revision,
            BranchAction::Edit { item_id, branch_id },
        )
        .await
    }
    pub async fn select_branch(
        &self,
        session_id: SessionId,
        branch_id: BranchId,
        revision: u64,
    ) -> Result<BranchChange> {
        self.change_branch(session_id, revision, BranchAction::Select { branch_id })
            .await
    }
    pub async fn withdraw(&self, session_id: SessionId, item_id: ItemId) -> Result<()> {
        self.call(false, 0, |reply| Command::Withdraw {
            session_id,
            item_id,
            reply,
        })
        .await
    }
    pub async fn cancel(&self, session_id: SessionId, turn_id: TurnId) -> Result<()> {
        self.call(true, 0, |reply| Command::CancelTurn {
            session_id,
            turn_id,
            reply,
        })
        .await
    }
    /// Cancel the active execution owning a specific input, without confusing identities.
    pub async fn cancel_input(&self, session_id: SessionId, item_id: ItemId) -> Result<()> {
        self.call(true, 0, |reply| Command::Cancel {
            session_id,
            item_id,
            reply,
        })
        .await
    }
    pub async fn stop(&self, root_id: SessionId) -> Result<()> {
        self.call(true, 0, |reply| Command::Stop { root_id, reply })
            .await
    }
    pub async fn resume(&self, root_id: SessionId) -> Result<()> {
        self.call(false, 0, |reply| Command::Resume { root_id, reply })
            .await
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
        self.call(false, model.len(), |reply| Command::SetModel {
            session_id,
            model,
            expected_revision,
            reply,
        })
        .await
    }
    pub async fn rename_session(
        &self,
        session_id: SessionId,
        title: String,
        expected_revision: u64,
    ) -> Result<()> {
        self.call(false, title.len(), |reply| Command::RenameSession {
            session_id,
            title,
            expected_revision,
            reply,
        })
        .await
    }
    pub async fn set_archived(
        &self,
        session_id: SessionId,
        value: bool,
        expected_revision: u64,
    ) -> Result<()> {
        self.call(false, 0, |reply| Command::SetArchived {
            session_id,
            value,
            expected_revision,
            reply,
        })
        .await
    }
    /// Archive exactly the requested project roots, at their captured revisions, in one transaction.
    pub async fn archive_sessions(
        &self,
        project_id: ProjectId,
        targets: Vec<SessionArchiveTarget>,
    ) -> Result<()> {
        self.call(false, std::mem::size_of_val(targets.as_slice()), |reply| {
            Command::ArchiveSessions {
                project_id,
                targets,
                reply,
            }
        })
        .await
    }
    pub async fn models(&self, current: Option<String>) -> Result<crate::ModelList> {
        self.call(false, current.as_ref().map_or(0, String::len), |reply| {
            Command::Models { current, reply }
        })
        .await
    }
    pub(crate) async fn replace_models(&self, config: crate::ModelConfiguration) -> Result<()> {
        let weight = serde_json::to_vec(&config)
            .map_err(|error| AshError::Config(error.into()))?
            .len();
        self.call(false, weight, |reply| Command::SaveModels { config, reply })
            .await
    }
    pub async fn reload_skills(&self) -> Result<()> {
        self.call(false, 0, |reply| Command::RefreshSkills { reply })
            .await
    }
    /// Read the authoritative ordinary and optional child defaults.
    pub async fn model_defaults(&self) -> Result<crate::ModelDefaults> {
        self.call(false, 0, |reply| Command::ModelDefaults { reply })
            .await
    }
    /// Set the child default, or clear it to follow the ordinary default.
    pub async fn set_child_default_model(&self, model: Option<String>) -> Result<()> {
        self.call(false, model.as_ref().map_or(0, String::len), |reply| {
            Command::ChildDefaultModel { model, reply }
        })
        .await
    }
    pub async fn set_default_model(&self, model: String) -> Result<()> {
        self.call(false, model.len(), |reply| Command::DefaultModel {
            model,
            reply,
        })
        .await
    }
    pub async fn observer(&self) -> Result<Observer> {
        self.call(false, 0, |reply| Command::Observer { reply })
            .await
    }
    pub async fn subscribe(&self, observer: u64, registration: u64, scope: Scope) -> Result<()> {
        self.subscribe_with_limit(
            observer,
            registration,
            scope,
            crate::HistoryLimit::default(),
        )
        .await
    }
    pub async fn subscribe_with_limit(
        &self,
        observer: u64,
        registration: u64,
        scope: Scope,
        history_limit: crate::HistoryLimit,
    ) -> Result<()> {
        self.call(false, 0, |reply| Command::Subscribe {
            observer,
            registration,
            scope,
            history_limit,
            reply,
        })
        .await
    }
    pub async fn unsubscribe(&self, observer: u64, registration: u64) -> Result<()> {
        self.call(true, 0, |reply| Command::Unsubscribe {
            observer,
            registration,
            reply,
        })
        .await
    }
    pub async fn release_observer(&self, observer: u64) -> Result<()> {
        self.call(true, 0, |reply| Command::ReleaseObserver {
            observer,
            reply,
        })
        .await
    }
    pub async fn drain(&self, root_id: SessionId) -> Result<()> {
        self.call(false, 0, |reply| Command::Drain { root_id, reply })
            .await
    }
    /// Shut down the Runtime and wait for it to release the Store.
    /// Dropping this wait does not cancel an initiated shutdown.
    pub async fn shutdown(&self) -> Result<()> {
        let mut task = self.task.lock().await;
        if !self.closing.swap(true, Ordering::AcqRel) {
            if let Some(runtime) = task.take() {
                *task = Some(
                    self.executor
                        .spawn(shutdown_runtime(self.control.clone(), runtime)),
                );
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

pub(crate) async fn request<T>(
    sender: &mpsc::Sender<Queued>,
    bytes: &Arc<Semaphore>,
    weight: usize,
    build: impl FnOnce(oneshot::Sender<Result<T>>) -> Command,
) -> Result<T> {
    let permit = if weight == 0 {
        None
    } else {
        Some(
            bytes
                .clone()
                .try_acquire_many_owned(
                    u32::try_from(weight).map_err(|_| AppError::PayloadTooLarge)?,
                )
                .map_err(|_| AppError::Overloaded)?,
        )
    };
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
#[path = "app_shutdown_tests.rs"]
mod shutdown_tests;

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
