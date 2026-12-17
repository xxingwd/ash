use super::*;
use crate::{
    runtime::dispatch::RuntimeModel,
    session::{CopyTarget, HistoryPage, HistoryRead, ItemDetail, QueueCursor, QueuePage},
    session_publication::{BranchScope, ExecutionId, OpeningCatalog, OpeningWatch},
    storage::session_access::RootRequest,
};

pub use crate::storage::agent_messages::AgentMessage;
pub use crate::storage::collaboration::{ChildReceipt, ChildRequest, ChildSource};

impl App {
    /// Whether this host opened real operator-managed configuration.
    pub fn settings_enabled(&self) -> bool {
        self.resources.has_builtin_extensions()
    }

    pub(super) fn validate_model(&self, model: &str) -> Result<()> {
        if model != self.model_route.as_ref() || self.settings_enabled() {
            let catalog = self.catalog.read();
            catalog
                .models
                .context_window(model)
                .map_err(|_| AppError::Forbidden)?;
            catalog
                .models
                .prepare(model)
                .map_err(|error| AshError::Config(error.into()))?;
        }
        Ok(())
    }

    pub(super) async fn start_injected(
        store: Store,
        config: AppConfig,
        model: RuntimeModel,
    ) -> Result<Self> {
        store.initialize_host(model.route.clone()).await?;
        let catalog = Catalog {
            models: model.models.clone(),
            selected: model.route.to_string(),
        };
        Ok(Self::start(
            store,
            config,
            catalog,
            Harness::custom(vec![], vec![]),
            model,
            None,
        ))
    }
}

use crate::session::validate_user_input;

impl App {
    /// Start trusted, host-provided local work under this session's lifetime.
    /// The work must observe cancellation and finish its cleanup before returning.
    /// This does not grant model dispatch or accept commands from RPC clients.
    pub async fn start_background_task<F, Fut>(
        &self,
        scope: BranchScope,
        title: String,
        work: F,
    ) -> Result<uuid::Uuid>
    where
        F: FnOnce(ash_core::CancellationToken) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<()>> + Send + 'static,
    {
        let title = title.trim().to_owned();
        if title.is_empty() || title.chars().any(char::is_control) {
            return Err(AppError::Conflict.into());
        }
        if title.len() > 120 {
            return Err(AppError::PayloadTooLarge.into());
        }
        self.call(false, title.len(), move |reply| Command::StartBackground {
            scope,
            title,
            work: Box::new(move |cancel| Box::pin(work(cancel))),
            origin: None,
            reply,
        })
        .await
    }

    /// Send a Followup tied to a consumed Item in the sender's active execution.
    /// Host-only capability; clients cannot provide trusted Agent provenance.
    pub async fn send_agent_message(&self, message: AgentMessage) -> Result<()> {
        self.ensure_open()?;
        let permit = self.write_budget(message.input.byte_len())?;
        self.store
            .send_agent_message(
                message,
                ash_core::InputMode::Steer,
                self.model_route.clone(),
                permit,
            )
            .await
    }

    /// Create a same-root child from a committed, consumed source Item.
    /// Host-only capability; there is no RPC accepting creation provenance.
    pub async fn create_child(&self, request: ChildRequest) -> Result<ChildReceipt> {
        self.ensure_open()?;
        let permit =
            self.write_budget(request.input.byte_len().saturating_add(request.name.len()))?;
        self.store
            .create_child(
                request,
                self.model_route.clone(),
                self.settings_enabled().then(|| self.catalog.clone()),
                permit,
            )
            .await
    }

    pub(super) fn root_config(&self, model: String) -> Result<ash_agent::AgentConfig> {
        let profile = self
            .settings_enabled()
            .then(|| ash_agent::Profile::builtin(&self.resources.config.profile))
            .transpose()?;
        Ok(ash_agent::AgentConfig::new(
            ash_core::ModelId::new(model),
            profile,
            None,
        ))
    }

    /// Create an ordinary root in an existing project. The selected
    /// branch is assigned once, and returned on an identical idempotent retry.
    pub async fn create_session(
        &self,
        id: SessionId,
        project: ProjectId,
        model: Option<String>,
    ) -> Result<BranchScope> {
        let model = model.unwrap_or_else(|| self.catalog.read().selected.clone());
        self.create_root(RootRequest {
            id,
            project,
            config: self.root_config(model)?,
            first: None,
        })
        .await
    }

    pub(super) async fn create_root(&self, root: RootRequest) -> Result<BranchScope> {
        self.ensure_open()?;
        let mut bytes = serde_json::to_vec(&root.config)
            .map_err(|e| AshError::Config(e.into()))?
            .len();
        if let Some((_, input)) = &root.first {
            validate_user_input(input)?;
            bytes = bytes.saturating_add(input.byte_len());
        }
        self.validate_model(root.config.model.as_str())?;
        let permit = self.write_budget(bytes)?;
        self.store.create_root(root, permit).await
    }

    pub async fn send(
        &self,
        branch: BranchId,
        item: ItemId,
        input: ash_core::Input,
        mode: ash_core::InputMode,
    ) -> Result<()> {
        self.ensure_open()?;
        validate_user_input(&input)?;
        let permit = self.write_budget(input.byte_len())?;
        self.store
            .submit_input(branch, item, input, mode, permit, self.model_route.clone())
            .await
    }

    pub async fn queue_page(
        &self,
        scope: BranchScope,
        after: QueueCursor,
        version: u64,
    ) -> Result<QueuePage> {
        self.ensure_open()?;
        self.store
            .read_session(
                scope.session_id,
                Some(scope.branch_id),
                self.model_route.clone(),
                move |c, owner, _, _| owner.queue_page(c, after, version),
            )
            .await
    }

    pub async fn promote(
        &self,
        branch: BranchId,
        item: ItemId,
        execution: ExecutionId,
    ) -> Result<()> {
        self.ensure_open()?;
        self.store
            .promote_input(branch, item, execution, self.model_route.clone())
            .await
    }

    /// Read an image from the selected queue or from the selected history cut.
    pub async fn attachment(
        &self,
        scope: BranchScope,
        item: ItemId,
        index: u64,
    ) -> Result<crate::Attachment> {
        self.ensure_open()?;
        self.store
            .read_attachment(
                scope.session_id,
                Some(scope.branch_id),
                item,
                index,
                self.model_route.clone(),
            )
            .await
    }

    /// Read the authorized selected branch without opening a watch.
    pub async fn read_session(
        &self,
        id: SessionId,
    ) -> Result<Arc<crate::session_publication::SessionSummary>> {
        self.ensure_open()?;
        self.store
            .read_session(
                id,
                None,
                self.model_route.clone(),
                |c, owner, session, stopping| owner.text_summary(c, session, stopping),
            )
            .await
    }

    pub async fn list_models(&self) -> Result<crate::ModelList> {
        if self.settings_enabled() {
            return self.models(None).await;
        }
        let route = self.model_route.to_string();
        let mut models = self.models(Some(route.clone())).await?;
        if !models.choices.iter().any(|choice| choice.id == route) {
            // An injected model can have a bound route without catalog metadata.
            let provider = route.split('/').next().unwrap_or(&route).to_owned();
            models.choices.push(crate::ModelOption {
                id: route.clone(),
                name: route,
                provider,
                current: true,
                recent: false,
            });
        }
        Ok(models)
    }

    pub async fn create_project(
        &self,
        directory: std::path::PathBuf,
        name: Option<String>,
    ) -> Result<crate::Project> {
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

    pub async fn rename_project(
        &self,
        id: ProjectId,
        name: Option<String>,
    ) -> Result<crate::Project> {
        self.ensure_open()?;
        let permit = self.write_budget(name.as_ref().map_or(0, String::len))?;
        self.store
            .update_project(id, Some(name), false, permit)
            .await
    }

    pub async fn remove_project(&self, id: ProjectId) -> Result<()> {
        self.ensure_open()?;
        let permit = self.write_budget(0)?;
        self.store.update_project(id, None, true, permit).await?;
        Ok(())
    }

    pub async fn reorder_project(&self, id: ProjectId, before: Option<ProjectId>) -> Result<()> {
        self.ensure_open()?;
        self.store.reorder_project(id, before).await
    }

    pub async fn archived(&self, after: i64) -> Result<crate::ArchivePage> {
        self.ensure_open()?;
        self.store.archived_sessions(after).await
    }

    pub async fn set_archived(&self, id: SessionId, archived: bool, expected: u64) -> Result<()> {
        self.ensure_open()?;
        self.store.archive_session(id, archived, expected).await
    }

    pub async fn rename_session(&self, id: SessionId, title: String, expected: u64) -> Result<()> {
        self.ensure_open()?;
        let title = title.trim();
        if title.is_empty() {
            return Err(AshError::Config("session title must not be empty".into()));
        }
        if title.chars().count() > 256 {
            return Err(AppError::PayloadTooLarge.into());
        }
        let permit = self.write_budget(title.len())?;
        self.store
            .rename_session(id, title.to_owned(), expected, permit)
            .await
    }

    pub async fn archive_sessions(
        &self,
        project: ProjectId,
        targets: Vec<crate::SessionArchiveTarget>,
    ) -> Result<()> {
        self.ensure_open()?;
        let mut unique = std::collections::HashSet::with_capacity(targets.len());
        if targets.is_empty()
            || targets
                .iter()
                .any(|target| !unique.insert(target.session_id))
        {
            return Err(AppError::Conflict.into());
        }
        let permit = self.write_budget(
            targets
                .len()
                .saturating_mul(std::mem::size_of::<crate::SessionArchiveTarget>()),
        )?;
        self.store.archive_sessions(project, targets, permit).await
    }

    /// Permanently delete an ordinary root and its settled managed children.
    pub async fn delete_session(&self, id: SessionId, expected: u64) -> Result<()> {
        self.ensure_open()?;
        self.store.delete_session(id, expected).await
    }

    pub async fn open_catalog(&self) -> Result<OpeningCatalog> {
        self.ensure_open()?;
        self.store.open_catalog().await
    }

    pub async fn watch_session(&self, scope: BranchScope) -> Result<OpeningWatch> {
        self.ensure_open()?;
        self.store
            .watch_session(scope, self.model_route.clone())
            .await
    }

    pub async fn withdraw(
        &self,
        session: SessionId,
        item: ItemId,
    ) -> Result<(Input, ash_core::InputMode)> {
        self.ensure_open()?;
        let wake = self.store.input_changes.clone();
        self.store
            .edit_root(
                session,
                None,
                self.model_route.clone(),
                move |c, owner, _, stopping| {
                    let receipt = owner.withdraw_input(c, item, stopping)?;
                    wake.ready.notify_one();
                    Ok(receipt)
                },
            )
            .await
    }

    pub async fn cancel_input(
        &self,
        session: SessionId,
        execution: ExecutionId,
        item: ItemId,
    ) -> Result<()> {
        self.ensure_open()?;
        self.store
            .edit_root(
                session,
                None,
                self.model_route.clone(),
                move |c, owner, _, _| owner.cancel_input(c, execution, item),
            )
            .await
    }

    /// Cancel only the named execution in the authorized selected branch.
    pub async fn cancel(&self, session: SessionId, execution: ExecutionId) -> Result<()> {
        self.ensure_open()?;
        self.store
            .edit_root(
                session,
                None,
                self.model_route.clone(),
                move |c, owner, _, _| owner.cancel_execution(c, execution),
            )
            .await
    }

    pub async fn fork_input(&self, scope: BranchScope, item: ItemId) -> Result<Input> {
        self.ensure_open()?;
        self.store.fork_input(scope, item).await
    }

    pub async fn fork_send(
        &self,
        source: BranchId,
        anchor: ItemId,
        expected: crate::session_publication::Position,
        item: ItemId,
        input: Input,
    ) -> Result<()> {
        self.ensure_open()?;
        validate_user_input(&input)?;
        let permit = self.write_budget(input.byte_len())?;
        self.store
            .fork_send(source, anchor, expected, item, input, permit)
            .await
    }

    pub async fn copy_session(
        &self,
        source: SessionId,
        destination: SessionId,
        anchor: Option<ItemId>,
    ) -> Result<()> {
        self.ensure_open()?;
        let permit = self.write_budget(0)?;
        self.store
            .copy_session(source, destination, anchor, permit)
            .await
    }

    pub async fn copy_target(
        &self,
        scope: BranchScope,
        anchor: ItemId,
    ) -> Result<Option<CopyTarget>> {
        self.ensure_open()?;
        self.store
            .read_session(
                scope.session_id,
                Some(scope.branch_id),
                self.model_route.clone(),
                move |c, owner, _, _| owner.copy_target(c, scope, anchor),
            )
            .await
    }

    pub async fn item_detail(
        &self,
        scope: BranchScope,
        item: ItemId,
    ) -> Result<Option<ItemDetail>> {
        self.ensure_open()?;
        self.store
            .read_session(
                scope.session_id,
                Some(scope.branch_id),
                self.model_route.clone(),
                move |c, owner, _, _| owner.item_detail(c, scope, item),
            )
            .await
    }

    pub async fn history(&self, scope: BranchScope, read: HistoryRead) -> Result<HistoryPage> {
        self.ensure_open()?;
        self.store
            .history(scope, self.model_route.clone(), read)
            .await
    }
}

#[cfg(test)]
#[path = "app_session_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "workspace_tests.rs"]
mod workspace_tests;

#[cfg(any(test, feature = "session-test-fixture"))]
use crate::execution::WorkspaceContext;

#[cfg(any(test, feature = "session-test-fixture"))]
impl App {
    /// In-process bootstrap for the inactive text route. Registers only the
    /// fixture's project; session and branch creation goes through the App API.
    #[doc(hidden)]
    pub async fn session_fixture(
        client: Arc<dyn ash_core::ModelClient>,
    ) -> Result<(Self, ProjectId)> {
        Self::build_fixture(
            client,
            None,
            WorkspaceContext::Disabled,
            crate::HostTools::default(),
        )
        .await
    }

    /// In-memory fixture that observes its registered workspace's AGENTS.md.
    #[doc(hidden)]
    pub async fn workspace_instructions_fixture(
        client: Arc<dyn ash_core::ModelClient>,
    ) -> Result<(Self, ProjectId)> {
        Self::build_fixture(
            client,
            None,
            WorkspaceContext::Snapshot,
            crate::HostTools::default(),
        )
        .await
    }

    /// Local arithmetic and workspace observations for inbox integration tests.
    #[doc(hidden)]
    pub async fn workspace_arithmetic_fixture(
        client: Arc<dyn ash_core::ModelClient>,
        gate: Arc<Semaphore>,
    ) -> Result<(Self, ProjectId)> {
        Self::arithmetic_with_workspace(
            client,
            [gate.clone(), gate],
            None,
            WorkspaceContext::LiveFixture,
        )
        .await
    }

    /// A pure integer sum fixture with no I/O.
    #[doc(hidden)]
    pub async fn arithmetic_fixture(
        client: Arc<dyn ash_core::ModelClient>,
        gate: Arc<Semaphore>,
    ) -> Result<(Self, ProjectId)> {
        Self::parallel_arithmetic_fixture(client, [gate.clone(), gate], None).await
    }

    #[doc(hidden)]
    pub async fn parallel_arithmetic_fixture(
        client: Arc<dyn ash_core::ModelClient>,
        gates: [Arc<Semaphore>; 2],
        completed: Option<[Arc<Semaphore>; 2]>,
    ) -> Result<(Self, ProjectId)> {
        Self::arithmetic_with_workspace(client, gates, completed, WorkspaceContext::Disabled).await
    }

    async fn arithmetic_with_workspace(
        client: Arc<dyn ash_core::ModelClient>,
        gates: [Arc<Semaphore>; 2],
        completed: Option<[Arc<Semaphore>; 2]>,
        workspace_context: WorkspaceContext,
    ) -> Result<(Self, ProjectId)> {
        let tool = ash_core::define_tool(
            "add",
            "Add two integers",
            move |_, args: serde_json::Value| {
                let slot =
                    usize::from(args.get("slot").and_then(serde_json::Value::as_u64) == Some(2));
                let gate = gates[slot].clone();
                let completed = completed.as_ref().map(|signals| signals[slot].clone());
                async move {
                    let sum = args
                        .get("a")
                        .and_then(serde_json::Value::as_i64)
                        .zip(args.get("b").and_then(serde_json::Value::as_i64))
                        .and_then(|(a, b)| a.checked_add(b))
                        .ok_or_else(|| {
                            ash_core::ToolError::Execution(
                                "expected two integers with a representable sum".into(),
                            )
                        })?;
                    gate.acquire()
                        .await
                        .map_err(|_| ash_core::ToolError::Cancelled)?
                        .forget();
                    // Echo a label to exercise the full-result/detail boundary.
                    let result = format!(
                        "{sum}: {}",
                        args.get("label")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("")
                    );
                    if let Some(completed) = completed {
                        completed.add_permits(1);
                    }
                    Ok(result)
                }
            },
        )?;
        Self::build_fixture(
            client,
            Some(tool),
            workspace_context,
            crate::HostTools::default(),
        )
        .await
    }

    /// In-memory fixture with explicitly registered model capabilities.
    #[doc(hidden)]
    pub async fn tools_fixture(
        client: Arc<dyn ash_core::ModelClient>,
        tools: crate::HostTools,
    ) -> Result<(Self, ProjectId)> {
        Self::build_fixture(client, None, WorkspaceContext::Disabled, tools).await
    }

    async fn build_fixture(
        client: Arc<dyn ash_core::ModelClient>,
        tool: Option<Arc<dyn ash_core::Tool>>,
        workspace_context: WorkspaceContext,
        tools: crate::HostTools,
    ) -> Result<(Self, ProjectId)> {
        use crate::storage::db;
        let mut c = rusqlite::Connection::open_in_memory().map_err(db)?;
        c.pragma_update(None, "foreign_keys", true).map_err(db)?;
        let project = ProjectId::new();
        let tx = c.transaction().map_err(db)?;
        ash_migrate::initialize_flat_preview(&tx).map_err(db)?;
        tx.execute(
            "INSERT INTO projects(id, directory) VALUES (?1,'/unused')",
            [project.to_string()],
        )
        .map_err(db)?;
        tx.commit().map_err(db)?;
        let route: Arc<str> = "fixture/text".into();
        let (store, _) = Store::in_memory_fixture(c);
        let app = Self::start_injected(
            store,
            AppConfig {
                data_dir: Default::default(),
                model: None,
                profile: "fixture".into(),
                skill: None,
            },
            RuntimeModel {
                route,
                injected: Some((client, ash_agent::DEFAULT_MAX_CONTEXT_TOKENS)),
                models: Arc::default(),
                tool,
                tools,
                workspace_context,
            },
        )
        .await?;
        Ok((app, project))
    }
}
