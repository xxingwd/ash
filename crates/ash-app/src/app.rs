use crate::{
    domain::BranchAction,
    harness::Resources,
    models::{Catalog, SharedCatalog},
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
    pub(crate) executor: Handle,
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
        let bash = crate::schedules::bash_path()?;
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
        let catalog = Arc::new(parking_lot::RwLock::new(Catalog { models, selected }));
        let mut runtime = Runtime::new(store.clone(), resources.clone(), catalog.clone());
        runtime.bot_schedules.bash = Some(bash);
        let executor = Handle::current();
        let task = executor.spawn(runtime.run(receiver, controls));
        Ok(Self {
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
    /// Read persisted Goal facts without observing or granting execution.
    pub async fn goal(&self, session: SessionId) -> Result<crate::GoalRecord> {
        self.ensure_open()?;
        self.store.read_goal(session).await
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
    pub async fn create_project(
        &self,
        directory: PathBuf,
        name: Option<String>,
    ) -> Result<Project> {
        self.ensure_open()?;
        let directory = tokio::task::spawn_blocking(move || {
            crate::project::canonical_working_dir(directory).map_err(|e| AshError::Config(e.into()))
        })
        .await
        .map_err(|e| AshError::Config(e.into()))??;
        self.ensure_open()?;
        let permit = self.write_budget(
            directory
                .as_os_str()
                .len()
                .saturating_add(name.as_ref().map_or(0, String::len)),
        )?;
        self.store.register_project(directory, name, permit).await
    }
    pub async fn update_project(
        &self,
        id: ProjectId,
        name: Option<String>,
        archived: bool,
    ) -> Result<Project> {
        self.ensure_open()?;
        let permit = self.write_budget(name.as_ref().map_or(0, String::len))?;
        self.store.update_project(id, name, archived, permit).await
    }
    /// Move an active project before another active project, or to the end.
    pub async fn reorder_project(
        &self,
        id: ProjectId,
        before_project_id: Option<ProjectId>,
    ) -> Result<()> {
        self.ensure_open()?;
        self.store.reorder_project(id, before_project_id).await
    }
    pub async fn sessions(
        &self,
        project_id: Option<ProjectId>,
        root_id: Option<SessionId>,
    ) -> Result<Vec<SessionView>> {
        self.ensure_open()?;
        self.store.session_headers(project_id, root_id).await
    }
    pub(crate) async fn create_host_agent(
        &self,
        operation: crate::operations::HostOperation,
        weight: usize,
    ) -> Result<crate::AgentReceipt> {
        use crate::operations::HostAction;

        self.ensure_open()?;
        let permit = self.write_budget(weight)?;
        let checked_directory = if matches!(&operation.action, HostAction::CreateInWorkspace { .. })
        {
            let directory = self
                .store
                .host_workspace_preflight(operation.clone())
                .await?;
            if let Some(directory) = &directory {
                crate::workspace::preflight(directory.clone()).await?;
            }
            directory
        } else {
            None
        };
        self.store
            .create_host(operation, checked_directory, self.catalog.clone(), permit)
            .await
    }

    pub async fn create_session(
        &self,
        id: SessionId,
        project_id: ProjectId,
        profile: Option<String>,
        model: Option<String>,
    ) -> Result<()> {
        self.ensure_open()?;
        let profile =
            ash_agent::Profile::builtin(profile.as_deref().unwrap_or(&self.config.profile))?;
        let permit = self.write_budget(model.as_ref().map_or(0, String::len))?;
        let catalog = self.catalog.clone();
        self.store
            .create_root(None, permit, move || {
                let current = catalog.read();
                let model = model.as_deref().unwrap_or(&current.selected);
                current
                    .models
                    .context_window(model)
                    .map_err(|e| AshError::Config(e.into()))?;
                Ok(crate::storage::new_root(id, project_id, model, profile))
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
        self.ensure_open()?;
        let input = crate::storage::ValidatedInput::new(input)?;
        let bytes = input.as_ref().byte_len().saturating_add(model.len());
        let permit = self.write_budget(bytes)?;
        let catalog = self.catalog.clone();
        let config = self.config.clone();
        self.store
            .start_session(
                crate::storage::SessionStart {
                    id,
                    project_id,
                    model,
                    item_id,
                    input,
                },
                permit,
                move |id, project_id, model| {
                    catalog
                        .read()
                        .models
                        .context_window(model)
                        .map_err(|e| AshError::Config(e.into()))?;
                    let profile = ash_agent::Profile::builtin(&config.profile)?;
                    Ok(crate::storage::new_root(id, project_id, model, profile))
                },
            )
            .await
            .map(|(branch, _)| branch)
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
        self.ensure_open()?;
        config.profile = config
            .profile
            .take()
            .map(ash_agent::Profile::validate_configuration)
            .transpose()?;
        let weight = serde_json::to_vec(&config)
            .map_err(|error| AshError::Config(error.into()))?
            .len();
        let permit = self.write_budget(weight)?;
        let value = crate::storage::configured_root(id, project_id, config);
        if let Some(workspace) = workspace {
            let Some(project) = self
                .store
                .prepare_creation_workspace(value.clone(), workspace)
                .await?
            else {
                return Ok(());
            };
            crate::workspace::preflight(project.directory).await?;
        }
        let catalog = self.catalog.clone();
        self.store
            .create_root(workspace, permit, move || {
                catalog
                    .read()
                    .models
                    .context_window(value.config.model.as_str())
                    .map_err(|e| AshError::Config(e.into()))?;
                Ok(value)
            })
            .await
    }

    /// Inspect the fixed workspace reference without resolving files or enabling work.
    /// The Session's project_id remains its product/list/subscription ownership.
    pub async fn workspace(&self, session: SessionId) -> Result<Project> {
        self.ensure_open()?;
        self.store.read_workspace(session).await
    }

    pub async fn session(&self, id: SessionId) -> Result<SessionView> {
        self.ensure_open()?;
        self.store.session_header(id).await
    }
    /// Stop and permanently delete a session and its child agents.
    pub async fn delete_session(
        &self,
        session_id: SessionId,
        expected_revision: u64,
    ) -> Result<()> {
        self.ensure_open()?;
        self.store
            .request_delete(session_id, expected_revision, false)
            .await
    }
    /// Read-only diagnostics, independent of the selected execution branch.
    pub async fn debug_turns(
        &self,
        session_id: SessionId,
        branch_id: Option<BranchId>,
        before: Option<TurnId>,
    ) -> Result<crate::DebugTurnPage> {
        self.ensure_open()?;
        self.store.debug_turns(session_id, branch_id, before).await
    }
    pub async fn debug_items(
        &self,
        session_id: SessionId,
        branch_id: Option<BranchId>,
        turn_id: TurnId,
        position: crate::ItemPosition,
    ) -> Result<crate::ItemPage> {
        self.ensure_open()?;
        self.store
            .debug_items(session_id, branch_id, turn_id, position)
            .await
    }
    pub async fn debug_item_detail(
        &self,
        session_id: SessionId,
        branch_id: Option<BranchId>,
        item_id: ItemId,
    ) -> Result<crate::ItemDetail> {
        self.ensure_open()?;
        self.store
            .debug_item_detail(session_id, branch_id, item_id)
            .await
    }
    /// Trusted Rust access to canonical facts; transport DTOs use filtered reads.
    pub async fn item(&self, id: ItemId) -> Result<Arc<Item>> {
        self.ensure_open()?;
        self.store.read_item(id).await
    }
    pub async fn turn(&self, id: TurnId) -> Result<Turn> {
        self.ensure_open()?;
        self.store.read_turn(id).await
    }
    /// Read bounded visible Item overviews without registering an observation.
    pub async fn item_overviews(
        &self,
        observed: SessionId,
        session: SessionId,
        branch: BranchId,
        turn: TurnId,
        item_ids: Vec<ItemId>,
    ) -> Result<Vec<crate::ItemOverview>> {
        self.ensure_open()?;
        self.store
            .item_overviews(observed, session, branch, turn, item_ids)
            .await
    }
    /// Query the current branch's Item, independently of any subscription.
    pub async fn item_detail(
        &self,
        observed_session: SessionId,
        session: SessionId,
        branch: BranchId,
        item: ItemId,
    ) -> Result<crate::ItemDetail> {
        self.ensure_open()?;
        self.store
            .item_detail(observed_session, session, branch, item)
            .await
    }
    /// Read the next bounded batch of confirmed assistant text for a CLI session.
    pub async fn confirmed_text_since(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        after: Option<u64>,
    ) -> Result<Vec<(u64, ItemId, String)>> {
        self.ensure_open()?;
        self.store
            .confirmed_text_since(session_id, turn_id, after)
            .await
    }
    pub async fn item_image(
        &self,
        session_id: SessionId,
        item_id: ItemId,
        content_index: u64,
    ) -> Result<crate::Attachment> {
        self.ensure_open()?;
        self.store
            .attachment(session_id, item_id, content_index)
            .await
    }
    /// Read a bounded history page, including a preview of the visible running turn.
    pub async fn history_page(
        &self,
        session: SessionId,
        branch: BranchId,
        position: crate::HistoryPosition,
        limit: crate::HistoryLimit,
    ) -> Result<crate::TurnHistoryPage> {
        self.ensure_open()?;
        self.store
            .history_page(session, branch, position, limit)
            .await
    }
    /// Read a committed queue page without creating an observation.
    pub async fn queue_page(
        &self,
        session: SessionId,
        branch: BranchId,
        after: Option<ash_core::QueueOrder>,
    ) -> Result<crate::QueuePage> {
        self.ensure_open()?;
        self.store.queue_page(session, branch, after).await
    }
    pub async fn timeline_page(
        &self,
        observed: SessionId,
        session: SessionId,
        branch: BranchId,
        turn: TurnId,
        position: crate::ItemPosition,
    ) -> Result<crate::TimelinePage> {
        self.ensure_open()?;
        self.store
            .timeline_page(observed, session, branch, turn, position)
            .await
    }
    pub async fn group_items_page(
        &self,
        observed: SessionId,
        session: SessionId,
        branch: BranchId,
        turn: TurnId,
        group: crate::ItemGroup,
        position: crate::ItemPosition,
    ) -> Result<crate::ItemPage> {
        self.ensure_open()?;
        self.store
            .group_items_page(observed, session, branch, turn, group, position)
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
        self.ensure_open()?;
        self.store.public_inputs(session_id, input_ids).await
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
        self.ensure_open()?;
        let input = crate::storage::ValidatedInput::new(input)?;
        let permit = self.write_budget(input.as_ref().byte_len())?;
        self.store
            .submit_user_input(branch_id, item_id, input, in_reply_to, mode, permit)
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
    pub async fn session_branches(&self, id: SessionId) -> Result<Vec<crate::BranchView>> {
        self.ensure_open()?;
        self.store.session_branches(id).await
    }
    pub async fn session_collaboration(&self, id: SessionId) -> Result<Vec<SessionView>> {
        self.ensure_open()?;
        self.store.session_collaboration(id).await
    }
    pub async fn project_sessions(&self, id: ProjectId) -> Result<Vec<SessionView>> {
        self.ensure_open()?;
        self.store.project_sessions(id).await
    }
    pub async fn archived_sessions(&self) -> Result<Vec<SessionView>> {
        self.ensure_open()?;
        self.store.archived_sessions().await
    }
    /// Explicit complete selected history for export and non-interactive consumers.
    pub async fn export_history(&self, session_id: SessionId) -> Result<Vec<(Turn, Vec<Item>)>> {
        self.ensure_open()?;
        self.store.export_history(session_id).await
    }
    pub async fn copy_session(&self, source: SessionId, destination: SessionId) -> Result<()> {
        self.ensure_open()?;
        self.store
            .copy_session(source, destination)
            .await
            .map(|_| ())
    }
    async fn change_branch(
        &self,
        session_id: SessionId,
        expected_revision: u64,
        action: BranchAction,
    ) -> Result<BranchChange> {
        self.ensure_open()?;
        let store = self.store.clone();
        self.executor
            .spawn(async move {
                store
                    .change_branch(session_id, action, expected_revision)
                    .await
            })
            .await
            .map_err(|error| AshError::Storage(error.into()))?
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
        self.ensure_open()?;
        self.store.withdraw(session_id, item_id).await.map(drop)
    }
    pub async fn cancel(&self, session_id: SessionId, turn_id: TurnId) -> Result<()> {
        self.ensure_open()?;
        self.store.cancel_execution(session_id, turn_id).await
    }
    /// Cancel the active execution owning a specific input, without confusing identities.
    pub async fn cancel_input(&self, session_id: SessionId, item_id: ItemId) -> Result<()> {
        self.ensure_open()?;
        self.store.cancel_input_execution(session_id, item_id).await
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
        self.store.resume_dispatch_scope(root_id).await.map(drop)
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
        let permit = self.write_budget(model.len())?;
        self.store
            .set_session_model(
                session_id,
                model,
                expected_revision,
                self.catalog.clone(),
                permit,
            )
            .await
    }
    pub async fn rename_session(
        &self,
        session_id: SessionId,
        title: String,
        expected_revision: u64,
    ) -> Result<()> {
        self.ensure_open()?;
        let permit = self.write_budget(title.len())?;
        self.store
            .rename_session(session_id, title, expected_revision, permit)
            .await
    }
    pub async fn set_archived(
        &self,
        session_id: SessionId,
        value: bool,
        expected_revision: u64,
    ) -> Result<()> {
        self.ensure_open()?;
        self.store
            .set_session_archived(session_id, value, expected_revision)
            .await
    }
    /// Archive exactly the requested project roots, at their captured revisions, in one transaction.
    pub async fn archive_sessions(
        &self,
        project_id: ProjectId,
        targets: Vec<SessionArchiveTarget>,
    ) -> Result<()> {
        self.ensure_open()?;
        let permit = self.write_budget(std::mem::size_of_val(targets.as_slice()))?;
        self.store
            .archive_sessions(project_id, targets, permit)
            .await
    }
    pub async fn models(&self, current: Option<String>) -> Result<crate::ModelList> {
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
        self.resources.refresh_skills();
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
    pub async fn observer(&self) -> Result<Observer> {
        self.ensure_open()?;
        self.store.observers.lock().create()
    }
    pub async fn subscribe(&self, observer: u64, scope: Scope) -> Result<()> {
        self.ensure_open()?;
        self.store.subscribe(observer, scope).await
    }
    pub async fn unsubscribe(&self, observer: u64, scope: Scope) -> Result<()> {
        self.store.observers.lock().unsubscribe(observer, &scope);
        Ok(())
    }
    pub async fn release_observer(&self, observer: u64) -> Result<()> {
        self.store.observers.lock().release(observer);
        Ok(())
    }
    /// Wait until the target root has no active or eligible work.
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
