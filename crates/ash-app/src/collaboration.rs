use crate::{
    app::{request, write_budget},
    models::SharedCatalog,
    operations::DeliveryMode,
    runtime::{Command, Queued, Runtime},
    storage::{CollaborationQuery, Result, Store, ToolChild},
    AgentProfile, AgentReceipt, AgentTask, CreateAgent, Session,
};
use ash_core::{
    AppError, AshError, ItemId, ProjectId, SessionId, Tool, ToolContext, ToolError, ToolOutput,
    ToolTimeout,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::{mpsc, Semaphore};

const COLLABORATION_INSTRUCTIONS: &str =
    "When spawn_agent is available, delegate only when parallel work, context isolation, or independent review materially benefits the task. \
     Account for briefing, repeated exploration, and integration costs. Unless your profile is coordination-only, \
     keep simple, tightly coupled, and immediate critical-path work local. \
     Prefer followup_task for related work that benefits from an existing child's context and fits its profile. \
     Spawn a new child when the scope is distinct or a fresh perspective is valuable; do not create one for each task phase. \
     Give each child a short, stable name describing its reusable responsibility, not its first task. \
     Names need not be unique; use agent_id to address a child. \
     Give each child a bounded task and the relevant context. Do not duplicate delegated work; keep parallel edits non-overlapping. \
     Continue useful, non-overlapping work while children run; wait only when their results are needed for your next step. \
     Child final reports are forwarded automatically. Final responses close the turn. In ordinary sessions, \
     reports arriving afterward remain queued until a new task or explicit Resume. \
     Enabled Bots may resume automatically on child reports unless paused or stopped.";

pub(crate) const TOOL_NAMES: [&str; 8] = [
    ToolKind::Spawn.name(),
    ToolKind::Send.name(),
    ToolKind::Followup.name(),
    ToolKind::Wait.name(),
    ToolKind::List.name(),
    ToolKind::Interrupt.name(),
    ToolKind::Workspaces.name(),
    ToolKind::WorkspaceAgents.name(),
];

pub(crate) struct Collaboration {
    tools: Vec<Arc<dyn Tool>>,
}
impl Collaboration {
    pub fn new(
        store: &Store,
        catalog: &SharedCatalog,
        sender: mpsc::WeakSender<Queued>,
        bytes: Arc<Semaphore>,
        session: &Session,
    ) -> Self {
        Self {
            tools: tools(store, catalog, sender, bytes, session),
        }
    }
}
#[async_trait::async_trait]
impl ash_core::Extension for Collaboration {
    fn id(&self) -> &str {
        "collaboration"
    }
    fn tool_names(&self) -> &[&str] {
        &TOOL_NAMES
    }
    async fn prepare(
        &self,
        _context: &ash_core::PrepareContext<'_>,
    ) -> Result<ash_core::PrepareOutput> {
        Ok(ash_core::PrepareOutput {
            sections: vec![ash_core::ContextUpdate::Section {
                source: "collaboration".into(),
                key: "guidance".into(),
                text: Some(COLLABORATION_INSTRUCTIONS.into()),
            }],
            tools: Some(ash_core::ToolContribution {
                tools: self.tools.clone(),
                policy: ash_core::ToolPolicy::Selected,
            }),
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ToolKind {
    Spawn,
    Send,
    Followup,
    Wait,
    List,
    Interrupt,
    Workspaces,
    WorkspaceAgents,
}
impl ToolKind {
    const fn name(self) -> &'static str {
        match self {
            Self::Spawn => "spawn_agent",
            Self::Send => "send_message",
            Self::Followup => "followup_task",
            Self::Wait => "wait_agent",
            Self::List => "list_agents",
            Self::Interrupt => "interrupt_agent",
            Self::Workspaces => "list_workspaces",
            Self::WorkspaceAgents => "query_workspace_agents",
        }
    }
}
fn tools(
    store: &Store,
    catalog: &SharedCatalog,
    sender: mpsc::WeakSender<Queued>,
    bytes: Arc<Semaphore>,
    session: &Session,
) -> Vec<Arc<dyn Tool>> {
    [
        ToolKind::Spawn,
        ToolKind::Send,
        ToolKind::Followup,
        ToolKind::Wait,
        ToolKind::List,
        ToolKind::Interrupt,
        ToolKind::Workspaces,
        ToolKind::WorkspaceAgents,
    ]
    .into_iter()
    .filter(|kind| {
        session.parent_id.is_none()
            || matches!(
                kind,
                ToolKind::Send
                    | ToolKind::Wait
                    | ToolKind::List
                    | ToolKind::Workspaces
                    | ToolKind::WorkspaceAgents
            )
    })
    .map(|kind| {
        Arc::new(AgentTool {
            kind,
            store: store.clone(),
            catalog: catalog.clone(),
            sender: sender.clone(),
            bytes: bytes.clone(),
        }) as Arc<dyn Tool>
    })
    .collect()
}
impl AgentReceipt {
    fn output(self) -> Result<ToolOutput> {
        serde_json::to_string(&self)
            .map(Into::into)
            .map_err(|e| AshError::Config(e.into()))
    }
}
struct AgentTool {
    kind: ToolKind,
    store: Store,
    catalog: SharedCatalog,
    sender: mpsc::WeakSender<Queued>,
    bytes: Arc<Semaphore>,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SpawnArgs {
    /// Short, non-blank name describing the child's reusable responsibility, not its first task. Need not be unique; use agent_id for subsequent calls.
    #[schemars(length(min = 1))]
    name: String,
    message: String,
    profile: Option<AgentProfile>,
    /// Original trusted channel request id. Required when delegating from a Bot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request_id: Option<ItemId>,
    /// Optional permitted registered workspace. Omission inherits the caller's fixed workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace: Option<ProjectId>,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SendArgs {
    agent_id: SessionId,
    message: String,
    /// Original trusted channel request id for a Bot followup task.
    #[serde(default)]
    request_id: Option<ItemId>,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Target {
    agent_id: SessionId,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct WorkspaceArgs {
    workspace: ProjectId,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

fn schema<T: schemars::JsonSchema>() -> Value {
    schemars::schema_for!(T).to_value()
}
fn args<'de, T: Deserialize<'de>>(
    value: impl serde::Deserializer<'de, Error = serde_json::Error>,
) -> Result<T> {
    T::deserialize(value).map_err(|e| AshError::Config(e.into()))
}
fn tool_error(error: AshError) -> ToolError {
    ToolError::Execution(error.to_string())
}

#[async_trait::async_trait]
impl Tool for AgentTool {
    fn name(&self) -> &str {
        self.kind.name()
    }
    fn description(&self) -> &str {
        match self.kind {
        ToolKind::Workspaces => "List permitted workspace identities, names, directories and current/self flags. Metadata only; this does not create, activate or grant filesystem isolation.",
        ToolKind::WorkspaceAgents => "Read bounded agent summaries in a visible workspace. Visibility is not control permission; controllable marks direct children that may be interrupted, while can_start_work also checks current workspace grants. Existing request and Stop guards still apply.",
        ToolKind::Spawn => "Create a new persistent direct child with a responsibility name and its first task. Returns immediately. The host forwards the child's final output automatically. Only roots can spawn.",
        ToolKind::Send => "Deliver a durable injected message to your parent or direct child. Use for progress, questions and coordination; do not duplicate the automatically forwarded final report. An idle recipient stays idle; a running recipient receives it before its next model request. Messages arriving during a final response wait for the next turn. Does not wait or interrupt.",
        ToolKind::Followup => "Queue a new or follow-up task for an existing direct child, preserving its context. Starts an idle child; a busy child begins it after its current execution ends. Does not interrupt current work. Do not use merely to collect a result; final reports are forwarded automatically.",
        ToolKind::Wait => "Wait until incoming input is available, any target is idle, paused or deleted, or the timeout expires. Returns only the reason and target states; report content arrives separately through the inbox before the next model request. Already-ready targets return immediately; after a partial result, wait only for remaining running or queued targets, or omit agent_ids to reselect working children. No targets returns immediately. Waiting never cancels children.",
        ToolKind::List => "List yourself, your parent and direct children with id (for agent_id), name, relation, status and queued count. Does not start or consume work.",
        ToolKind::Interrupt => "Stop a direct child and wait for its active execution to end. Preserves queued input and history; use followup_task to restart deliberately.",
    }
    }
    fn timeout(&self) -> ToolTimeout {
        ToolTimeout::Disabled
    }
    fn acquires_tool_permit(&self) -> bool {
        false
    }
    fn parameters_schema(&self) -> Value {
        match self.kind {
            ToolKind::Spawn => schema::<SpawnArgs>(),
            ToolKind::Send | ToolKind::Followup => schema::<SendArgs>(),
            ToolKind::Wait => schema::<crate::waiting::WaitAgents>(),
            ToolKind::List | ToolKind::Workspaces => schema::<Empty>(),
            ToolKind::WorkspaceAgents => schema::<WorkspaceArgs>(),
            ToolKind::Interrupt => schema::<Target>(),
        }
    }
    fn preview(&self, input: &Value) -> ash_core::ToolPreview {
        let mut preview =
            ash_core::ToolPreview::text(input["message"].as_str().unwrap_or_default());
        preview.resource = input["agent_id"]
            .as_str()
            .and_then(|id| id.parse().ok())
            .map(|session_id| ash_core::ToolResource::Session { session_id });
        preview.waiting_for_agent = matches!(self.kind, ToolKind::Wait | ToolKind::Interrupt);
        preview
    }
    fn finish_preview(&self, preview: &mut ash_core::ToolPreview, output: &ToolOutput) {
        if matches!(self.kind, ToolKind::Spawn) {
            if let Ok(receipt) = serde_json::from_str::<AgentReceipt>(&output.text) {
                preview.resource = Some(ash_core::ToolResource::Session {
                    session_id: receipt.agent_id,
                });
            }
        }
    }
    async fn execute(
        &self,
        context: ToolContext,
        value: Value,
    ) -> std::result::Result<ToolOutput, ToolError> {
        let read = match self.kind {
            ToolKind::List | ToolKind::Workspaces => {
                let _: Empty = args(&value).map_err(tool_error)?;
                Some(if matches!(self.kind, ToolKind::List) {
                    CollaborationQuery::Agents
                } else {
                    CollaborationQuery::Workspaces
                })
            }
            ToolKind::WorkspaceAgents => {
                let args: WorkspaceArgs = args(&value).map_err(tool_error)?;
                Some(CollaborationQuery::WorkspaceAgents(args.workspace))
            }
            _ => None,
        };
        if let Some(query) = read {
            return self
                .store
                .read_collaboration_tool(context, query)
                .await
                .map_err(tool_error);
        }
        let sender = self
            .sender
            .upgrade()
            .ok_or_else(|| ToolError::Execution("host is closed".into()))?;
        let size = serde_json::to_vec(&value)
            .map_err(|e| ToolError::Execution(e.to_string()))?
            .len();
        self.execute_active(context, value, &sender, size)
            .await
            .map_err(tool_error)
    }
}

impl AgentTool {
    async fn execute_active(
        &self,
        context: ToolContext,
        value: Value,
        sender: &mpsc::Sender<Queued>,
        size: usize,
    ) -> Result<ToolOutput> {
        match self.kind {
            ToolKind::Spawn => {
                let spawn: SpawnArgs = args(value)?;
                let permit = write_budget(&self.bytes, size)?;
                // Keep the canonical, originally persisted tool recipe for replay.
                let spec = serde_json::to_value(&spawn).map_err(|e| AshError::Config(e.into()))?;
                let preflight = if let Some(workspace) = spawn.workspace {
                    let directory = self
                        .store
                        .tool_workspace_preflight(context.clone(), workspace, spec.clone())
                        .await?;
                    if let Some(directory) = &directory {
                        crate::workspace::preflight(directory.clone()).await?;
                    }
                    directory
                } else {
                    None
                };
                self.store
                    .create_tool_child(
                        context,
                        ToolChild {
                            request: CreateAgent {
                                name: spawn.name,
                                input: spawn.message.into(),
                                profile: spawn.profile,
                                request_id: spawn.request_id,
                            },
                            workspace: spawn.workspace,
                            spec,
                            preflight,
                        },
                        self.catalog.clone(),
                        permit,
                    )
                    .await?
                    .output()
            }
            ToolKind::Send | ToolKind::Followup => {
                let send: SendArgs = args(value)?;
                let mode = if matches!(self.kind, ToolKind::Send) {
                    DeliveryMode::Inject
                } else {
                    DeliveryMode::Followup
                };
                let permit = write_budget(&self.bytes, size)?;
                self.store
                    .deliver_tool_input(
                        context,
                        send.agent_id,
                        AgentTask {
                            input: send.message.into(),
                            request_id: send.request_id,
                        },
                        mode,
                        permit,
                    )
                    .await?
                    .output()
            }
            ToolKind::Interrupt => {
                let target: Target = args(value)?;
                let permit = write_budget(&self.bytes, size)?;
                let settled = self
                    .store
                    .interrupt_tool_child(context, target.agent_id, permit)
                    .await?;
                tokio::select! {
                    biased;
                    _ = settled.cancelled() => {},
                    _ = self.store.shutdown.cancelled() => return Err(AppError::StorageUnavailable.into()),
                }
                Ok(json!({"agent_id": target.agent_id, "interrupted": true})
                    .to_string()
                    .into())
            }
            ToolKind::Wait => {
                let args = args(value)?;
                request(sender, &self.bytes, size, |reply| Command::WaitAgent {
                    context,
                    args,
                    reply,
                })
                .await
            }
            ToolKind::List | ToolKind::Workspaces | ToolKind::WorkspaceAgents => {
                Err(AppError::Conflict.into())
            }
        }
    }
}

impl Runtime {
    pub(crate) fn validate_context(&self, context: &ToolContext) -> Result<()> {
        let active = self
            .active
            .get(&context.session_id)
            .ok_or(AppError::Conflict)?;
        if active.turn.id != crate::operations::invocation_ref(context).turn_id {
            return Err(AppError::Conflict.into());
        }
        if context.cancellation.is_cancelled() {
            return Err(AshError::Cancelled);
        }
        if self.is_stopping(&active.session) {
            return Err(AppError::Busy.into());
        }
        Ok(())
    }
    pub(crate) async fn publish_agent_input(
        &mut self,
        session: &Session,
        input: Arc<ash_core::Item>,
        fresh: bool,
    ) -> Result<()> {
        if fresh {
            tracing::debug!(target: "ash_app::execution", phase = "queued", session_id = %session.id, branch_id = %session.selected_branch_id, turn_id = %input.turn_id, item_id = %input.id);
            self.publish(
                crate::Change::QueueChanged {
                    session_id: session.id,
                },
                Some(session),
            );
            self.wake_dispatch(session.id);
            self.publish_history_changed(session);
            self.publish_session(session.id).await?;
        }
        Ok(())
    }
    pub(crate) fn publish_history_changed(&mut self, session: &Session) {
        self.publish(
            crate::Change::HistoryChanged {
                session_id: session.id,
            },
            Some(session),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_catalog() -> SharedCatalog {
        Arc::new(parking_lot::RwLock::new(crate::models::Catalog {
            models: Arc::new(crate::Models::from_config(serde_json::from_value(json!({
                "providers": { "p": { "models": { "m": { "protocol": "openai", "context_window": 200000 } } } }
            })).unwrap()).unwrap()),
            selected: "p/m".into(),
        }))
    }

    #[tokio::test]
    async fn every_boundary_returns_collaboration_guidance_and_tools() {
        use ash_core::Extension;

        let (sender, _) = mpsc::channel(1);
        let db = tempfile::tempdir().unwrap();
        let store = Store::open(db.path()).await.unwrap();
        let tool: Arc<dyn Tool> = Arc::new(AgentTool {
            kind: ToolKind::Wait,
            store: store.clone(),
            catalog: test_catalog(),
            sender: sender.downgrade(),
            bytes: Arc::new(Semaphore::new(1024)),
        });
        let collaboration = Collaboration {
            tools: vec![tool.clone()],
        };
        let directory = tempfile::tempdir().unwrap();
        let cancellation = ash_core::CancellationToken::new();
        for boundary in [
            ash_core::PrepareBoundary::Start,
            ash_core::PrepareBoundary::ModelRequest,
            ash_core::PrepareBoundary::ToolBatch,
        ] {
            let output = collaboration
                .prepare(&ash_core::PrepareContext {
                    session_id: SessionId::new(),
                    turn_id: ash_core::TurnId::new(),
                    working_directory: directory.path(),
                    cancellation: &cancellation,
                    boundary,
                })
                .await
                .unwrap();
            assert!(matches!(
                output.sections.as_slice(),
                [ash_core::ContextUpdate::Section { source, key, text: Some(text) }]
                    if source == "collaboration" && key == "guidance" && text == COLLABORATION_INSTRUCTIONS
            ));
            let contribution = output.tools.unwrap();
            assert_eq!(contribution.policy, ash_core::ToolPolicy::Selected);
            assert!(Arc::ptr_eq(&contribution.tools[0], &tool));
        }
    }

    #[test]
    fn collaboration_arguments_reject_old_modes_empty_profiles_and_missing_tasks() {
        assert!(args::<SpawnArgs>(json!({})).is_err());
        assert!(args::<SpawnArgs>(json!({"name":"reviewer"})).is_err());
        assert!(args::<SpawnArgs>(json!({"message":"task"})).is_err());
        assert!(
            args::<SpawnArgs>(json!({"name":"reviewer","message":"task","profile":""})).is_err()
        );
        assert!(
            args::<SpawnArgs>(json!({"name":"reviewer","message":"task","reply_mode":"sync"}))
                .is_err()
        );
        let valid: SpawnArgs = args(json!({"name":"reviewer","message":"task"})).unwrap();
        assert_eq!(valid.name, "reviewer");
        assert!(valid.profile.is_none());
        for name in ["default", "explore", "review"] {
            assert!(
                args::<SpawnArgs>(json!({"name":"reviewer","message":"task","profile":name}))
                    .is_ok()
            );
        }
        assert!(
            args::<SendArgs>(json!({"session_id":SessionId::new(), "message":"task"})).is_err()
        );
    }

    #[test]
    fn spawn_schema_requires_a_responsibility_name_and_first_task() {
        let schema = schema::<SpawnArgs>();
        assert_eq!(schema["required"], json!(["name", "message"]));
        insta::assert_json_snapshot!(schema["properties"]["name"], @r#"
        {
          "description": "Short, non-blank name describing the child's reusable responsibility, not its first task. Need not be unique; use agent_id for subsequent calls.",
          "minLength": 1,
          "type": "string"
        }
        "#);
    }

    #[tokio::test]
    async fn advisory_tools_read_without_draining_the_mailbox_or_writer() {
        use ash_core::{Extension, InputMode, PartId, TurnId};
        use tokio::sync::oneshot;
        use tokio::time::{timeout, Duration};

        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let root = crate::tests::store_root(&store, directory.path()).await;
        let owner = store.session(root).await.unwrap();
        let mut child = owner.clone();
        child.id = "00000000-0000-0000-0000-000000000001".parse().unwrap();
        child.name = "reviewer".into();
        child.parent_id = Some(root);
        child.selected_branch_id = ash_core::BranchId::new();
        store.create_session(child.clone()).await.unwrap();
        for branch in [
            owner.selected_branch_id,
            child.selected_branch_id,
            child.selected_branch_id,
        ] {
            store
                .submit_user_input(
                    branch,
                    ItemId::new(),
                    crate::storage::ValidatedInput::new("task".into()).unwrap(),
                    None,
                    InputMode::Followup,
                    None,
                )
                .await
                .unwrap();
        }
        store
            .set_dispatch_state(child.id, crate::storage::DispatchState::Paused)
            .await
            .unwrap();
        let (_, turn) = store
            .claim_dispatch(owner.selected_branch_id, None)
            .await
            .unwrap()
            .unwrap();
        let context = ToolContext {
            session_id: root,
            turn_id: turn.id,
            part_id: PartId::new(),
            cancellation: store.execution_cancellation(turn.id),
            deadline: None,
        };
        let (sender, mut commands) = mpsc::channel(1);
        let (reply, _fence) = oneshot::channel();
        assert!(sender
            .try_send(Queued {
                command: Command::TestFence { reply },
                _bytes: None
            })
            .is_ok());
        let bytes = Arc::new(Semaphore::new(1024));
        let tools = tools(
            &store,
            &test_catalog(),
            sender.downgrade(),
            bytes.clone(),
            &owner,
        );
        let goals = crate::goals::Goals::new(store.clone(), sender.downgrade(), bytes, &owner);
        let goal_tools = goals
            .prepare(&ash_core::PrepareContext {
                session_id: root,
                turn_id: turn.id,
                working_directory: directory.path(),
                cancellation: &context.cancellation,
                boundary: ash_core::PrepareBoundary::Start,
            })
            .await
            .unwrap()
            .tools
            .unwrap()
            .tools;
        let (entered, ready) = oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let parked = {
            let store = store.clone();
            tokio::spawn(async move {
                store
                    .call(move |_| {
                        entered.send(()).unwrap();
                        let _ = gate.recv();
                        Ok(())
                    })
                    .await
            })
        };
        timeout(Duration::from_secs(5), ready)
            .await
            .unwrap()
            .unwrap();
        let read = |name, args| {
            let tool = tools
                .iter()
                .chain(&goal_tools)
                .find(|tool| tool.name() == name)
                .unwrap();
            let context = context.clone();
            async move {
                let output = timeout(Duration::from_secs(5), tool.execute(context, args))
                    .await
                    .unwrap()
                    .unwrap();
                serde_json::from_str::<Value>(&output.text).unwrap()
            }
        };
        let members = read("list_agents", json!({})).await;
        let entry = members
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == json!(child.id))
            .unwrap();
        assert_eq!(
            entry,
            &json!({"id":child.id,"name":"reviewer","relation":"child","status":"paused","queued":2})
        );
        let workspaces = read("list_workspaces", json!({})).await;
        assert_eq!(workspaces[0]["id"], json!(owner.project_id));
        assert_eq!(workspaces[0]["current"], true);
        let visible = read(
            "query_workspace_agents",
            json!({"workspace":owner.project_id}),
        )
        .await;
        assert!(visible
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["active_turn_id"] == json!(turn.id)));
        let goal = read("read_goal", json!({})).await;
        assert_eq!(goal["session_id"], json!(root));
        assert_eq!(goal["revision"], 0);
        let queries = tools
            .iter()
            .find(|tool| tool.name() == "query_workspace_agents")
            .unwrap();
        assert!(queries
            .execute(context.clone(), json!({"workspace":ProjectId::new()}))
            .await
            .is_err());
        assert!(queries
            .execute(
                ToolContext {
                    turn_id: TurnId::new(),
                    ..context
                },
                json!({"workspace":owner.project_id})
            )
            .await
            .is_err());
        assert!(matches!(
            commands.try_recv().unwrap().command,
            Command::TestFence { .. }
        ));
        release.send(()).unwrap();
        parked.await.unwrap().unwrap();
        store.close().await.unwrap();
    }

    #[test]
    fn wait_schema_documents_target_selection_and_timeout() {
        let schema = schema::<crate::waiting::WaitAgents>();
        insta::assert_json_snapshot!(schema["properties"], @r#"
        {
          "agent_ids": {
            "description": "Direct child IDs to wait for (at most 200 distinct IDs). Omit to select children currently running or with pending startable input; the selection is fixed for this call.",
            "items": {
              "type": "string"
            },
            "type": [
              "array",
              "null"
            ]
          },
          "timeout": {
            "description": "Timeout in seconds. Defaults to 30; allowed range is 1–300.",
            "format": "uint64",
            "maximum": 300,
            "minimum": 1,
            "type": [
              "integer",
              "null"
            ]
          }
        }
        "#);
    }

    #[tokio::test]
    async fn child_tools_cannot_spawn_followup_or_interrupt() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let (sender, _) = mpsc::channel(1);
        let mut session = crate::Session {
            id: SessionId::new(),
            project_id: ash_core::ProjectId::new(),
            parent_id: None,
            root_id: SessionId::new(),
            selected_branch_id: ash_core::BranchId::new(),
            name: "root".into(),
            title: None,
            config: ash_agent::AgentConfig::new(ash_core::ModelId::new("p/m"), None, None),
            origin: None,
            created_at: String::new(),
            updated_at: String::new(),
            revision: 0,
            archived: false,
        };
        let bytes = Arc::new(Semaphore::new(1024));
        let root_tools = tools(
            &store,
            &test_catalog(),
            sender.downgrade(),
            bytes.clone(),
            &session,
        );
        assert_eq!(
            root_tools
                .iter()
                .map(|tool| tool.name())
                .collect::<Vec<_>>(),
            [
                "spawn_agent",
                "send_message",
                "followup_task",
                "wait_agent",
                "list_agents",
                "interrupt_agent",
                "list_workspaces",
                "query_workspace_agents"
            ]
        );
        assert!(root_tools
            .iter()
            .all(|tool| !tool.acquires_tool_permit() && tool.timeout() == ToolTimeout::Disabled));
        session.parent_id = Some(session.root_id);
        let child_tools = tools(&store, &test_catalog(), sender.downgrade(), bytes, &session);
        assert_eq!(
            child_tools
                .iter()
                .map(|tool| tool.name())
                .collect::<Vec<_>>(),
            [
                "send_message",
                "wait_agent",
                "list_agents",
                "list_workspaces",
                "query_workspace_agents"
            ]
        );
    }
}
