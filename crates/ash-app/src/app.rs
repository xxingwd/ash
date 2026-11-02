use crate::{
    domain::BranchAction,
    runtime::{Command, Queued, Resources, Runtime},
    storage::{Result, Store},
    AppConfig, BranchChange, Models, Observer, Project, Scope, SessionView,
};
use ash_core::{
    AppError, AshError, BranchId, Input, Message, MessageId, PartId, ProjectId, SessionId,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::sync::{mpsc, oneshot, Mutex, Semaphore};

pub struct App {
    instance_id: uuid::Uuid,
    config: Arc<AppConfig>,
    sender: mpsc::Sender<Queued>,
    control: mpsc::Sender<Queued>,
    bytes: Arc<Semaphore>,
    closing: AtomicBool,
    task: Mutex<Option<tokio::task::JoinHandle<Result<()>>>>,
}
impl App {
    pub async fn load(config: AppConfig) -> Result<Self> {
        let options = config.clone();
        let models = tokio::task::spawn_blocking(move || Models::load(&options))
            .await
            .map_err(|e| AshError::Config(e.to_string()))?
            .map_err(|e| AshError::Config(e.to_string()))?;
        Self::open(config, models).await
    }
    /// Open the same persistent host with explicitly supplied external model capabilities.
    pub async fn open(config: AppConfig, models: Arc<Models>) -> Result<Self> {
        let store = Store::open(&config.data_dir).await?;
        let config = Arc::new(config);
        let selected = models
            .select(
                config.model.as_deref(),
                store.preference("model".into()).await?.as_deref(),
            )
            .map_err(|e| AshError::Config(e.to_string()))?;
        store
            .set_preference("model".into(), selected.clone())
            .await?;
        let (sender, receiver) = mpsc::channel(128);
        let (control, controls) = mpsc::channel(16);
        let bytes = Arc::new(Semaphore::new(16 * 1024 * 1024));
        let resources = Arc::new(Resources::new(
            config.clone(),
            sender.downgrade(),
            bytes.clone(),
        ));
        let runtime = Runtime::new(store, resources, selected, models);
        let task = tokio::spawn(runtime.run(receiver, controls));
        Ok(Self {
            instance_id: uuid::Uuid::new_v4(),
            config,
            sender,
            control,
            bytes,
            closing: AtomicBool::new(false),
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
    pub async fn create_project(
        &self,
        directory: PathBuf,
        name: Option<String>,
    ) -> Result<Project> {
        let directory = tokio::task::spawn_blocking(move || {
            crate::project::canonical_working_dir(directory)
                .map_err(|e| AshError::Config(e.to_string()))
        })
        .await
        .map_err(|e| AshError::Config(e.to_string()))??;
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
    pub async fn message(&self, id: MessageId) -> Result<Arc<Message>> {
        self.call(false, 0, |reply| Command::Message { id, reply })
            .await
    }
    pub async fn public_message(
        &self,
        session_id: SessionId,
        message_id: MessageId,
    ) -> Result<Arc<crate::MessageView>> {
        self.call(false, 0, |reply| Command::PublicMessage {
            session_id,
            message_id,
            reply,
        })
        .await
    }
    /// Read only the requested durable text Parts, in execution order.
    pub async fn confirmed_text(
        &self,
        id: MessageId,
        part_ids: Vec<PartId>,
    ) -> Result<Vec<(PartId, String)>> {
        self.call(false, 0, |reply| Command::ConfirmedText {
            id,
            part_ids,
            reply,
        })
        .await
    }
    pub async fn tool_input(
        &self,
        session_id: SessionId,
        message_id: MessageId,
        part_id: ash_core::PartId,
    ) -> Result<crate::ToolInputResponse> {
        self.call(false, 0, |reply| Command::ToolInput {
            session_id,
            message_id,
            part_id,
            reply,
        })
        .await
    }
    pub async fn tool_result(
        &self,
        session_id: SessionId,
        message_id: MessageId,
        part_id: ash_core::PartId,
    ) -> Result<crate::ToolResultResponse> {
        self.call(false, 0, |reply| Command::ToolResult {
            session_id,
            message_id,
            part_id,
            reply,
        })
        .await
    }
    pub async fn attachment(
        &self,
        session_id: SessionId,
        message_id: MessageId,
        part_id: ash_core::PartId,
        position: u32,
    ) -> Result<crate::Attachment> {
        self.call(false, 0, |reply| Command::Attachment {
            session_id,
            message_id,
            part_id,
            position,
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
    pub async fn file_change_patch(
        &self,
        session_id: SessionId,
        id: MessageId,
        position: u32,
    ) -> Result<Option<String>> {
        self.call(false, 0, |reply| Command::FileChangePatch {
            session_id,
            id,
            position,
            reply,
        })
        .await
    }
    pub async fn send(
        &self,
        branch_id: BranchId,
        message_id: MessageId,
        input: Input,
        in_reply_to: Option<MessageId>,
    ) -> Result<()> {
        let bytes = input.byte_len();
        input.validate()?;
        self.call(false, bytes, |reply| Command::Send {
            branch_id,
            message_id,
            input,
            in_reply_to,
            reply,
        })
        .await
    }
    pub async fn read_session(&self, id: SessionId) -> Result<crate::Snapshot> {
        self.call(false, 0, |reply| Command::ReadSession { id, reply })
            .await
    }
    /// Explicit complete selected history for export and non-interactive consumers.
    pub async fn export_history(&self, session_id: SessionId) -> Result<Vec<Arc<Message>>> {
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
        after: Option<MessageId>,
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
        assistant: MessageId,
        branch_id: BranchId,
        input: MessageId,
        revision: u64,
    ) -> Result<BranchChange> {
        self.change_branch(
            session_id,
            revision,
            BranchAction::Regenerate {
                assistant,
                branch_id,
                input,
            },
        )
        .await
    }
    pub async fn edit(
        &self,
        session_id: SessionId,
        user: MessageId,
        branch_id: BranchId,
        revision: u64,
    ) -> Result<BranchChange> {
        self.change_branch(session_id, revision, BranchAction::Edit { user, branch_id })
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
    pub async fn withdraw(&self, session_id: SessionId, message_id: MessageId) -> Result<()> {
        self.call(false, 0, |reply| Command::Withdraw {
            session_id,
            message_id,
            reply,
        })
        .await
    }
    pub async fn cancel(&self, session_id: SessionId, message_id: MessageId) -> Result<()> {
        self.call(true, 0, |reply| Command::Cancel {
            session_id,
            message_id,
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
    pub async fn set_mark(
        &self,
        session_id: SessionId,
        mark: String,
        value: bool,
        expected_revision: u64,
    ) -> Result<()> {
        self.call(false, mark.len(), |reply| Command::SetMark {
            session_id,
            mark,
            value,
            expected_revision,
            reply,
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
            .map_err(|error| AshError::Config(error.to_string()))?
            .len();
        self.call(false, weight, |reply| Command::SaveModels { config, reply })
            .await
    }
    pub async fn reload_skills(&self) -> Result<()> {
        self.call(false, 0, |reply| Command::RefreshSkills { reply })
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
    pub async fn shutdown(&self) -> Result<()> {
        let mut task = self.task.lock().await;
        if let Some(handle) = task.take() {
            self.closing.store(true, Ordering::Release);
            let (reply, result) = oneshot::channel();
            let sent = self
                .control
                .send(Queued {
                    command: Command::Shutdown { reply },
                    _bytes: None,
                })
                .await;
            let response = if sent.is_ok() {
                result
                    .await
                    .map_err(|_| AshError::from(AppError::StorageUnavailable))
            } else {
                Err(AppError::StorageUnavailable.into())
            };
            let joined = handle.await.map_err(|e| AshError::Storage(e.to_string()))?;
            joined?;
            response??;
        }
        Ok(())
    }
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
