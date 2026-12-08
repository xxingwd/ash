//! Host-owned runtime capabilities, separate from a Session's durable AgentConfig.
use crate::{
    runtime::Queued,
    storage::{Result, Store},
    turn_context, AppConfig, Models, Project, Session,
};
use ash_agent::{engine, Agent, Profile, PromptContext};
use ash_core::{AshError, BranchId, Extension, ModelClient, Tool, TurnId};
use std::{path::PathBuf, sync::Arc};
use tokio::sync::{mpsc, Semaphore};

/// Trusted runtime resources for one App, not a serializable agent definition.
///
/// The default preserves file tools, Instructions, Skills, MCP and Collaboration.
/// A custom harness installs only supplied tools/extensions. Both retain the
/// project's working-directory Environment and the same execution/confirmation loop.
/// Session definitions remain complete AgentConfig snapshots; reopen must supply
/// the capabilities they reference again. Strict profiles reject missing tools.
#[derive(Clone)]
pub struct Harness {
    builtins: bool,
    tools: Vec<Arc<dyn Tool>>,
    extensions: Vec<Arc<dyn Extension>>,
}

impl Default for Harness {
    fn default() -> Self {
        Self {
            builtins: true,
            tools: Vec::new(),
            extensions: Vec::new(),
        }
    }
}

impl Harness {
    /// Use explicit capabilities without loading product Instructions/Skills/MCP
    /// settings or granting built-in file/collaboration tools.
    pub fn custom(tools: Vec<Arc<dyn Tool>>, extensions: Vec<Arc<dyn Extension>>) -> Self {
        Self {
            builtins: false,
            tools,
            extensions,
        }
    }

    /// Add host capabilities; Profile tool selection still applies during preparation.
    #[must_use]
    pub fn with_tools(mut self, tools: Vec<Arc<dyn Tool>>) -> Self {
        self.tools.extend(tools);
        self
    }

    /// Add preparation sources with the existing Extension refresh/cancellation contract.
    #[must_use]
    pub fn with_extensions(mut self, extensions: Vec<Arc<dyn Extension>>) -> Self {
        self.extensions.extend(extensions);
        self
    }
}

/// The capability boundary selected by Runtime at admission.
#[derive(Clone, Copy)]
pub(crate) enum ExecutionRole {
    Ordinary,
    Bot,
}

impl ExecutionRole {
    pub fn is_bot(self) -> bool {
        !matches!(self, Self::Ordinary)
    }
}

pub(crate) struct ExecutionEnvironment {
    pub workspace: Project,
    pub role: ExecutionRole,
}

/// The selected history and, for conversation runs, the input to replay as current.
pub(crate) struct ExecutionHistory {
    pub branch_id: BranchId,
    pub current: Option<TurnId>,
}

pub(crate) struct PreparedExecution {
    pub route: String,
    pub client: Arc<dyn ModelClient>,
    pub agent: Agent,
    pub context: engine::ExecutionContext,
}

struct Builtins {
    mcp: Arc<crate::extensions::Mcp>,
    skills: Arc<crate::extensions::Skills>,
    instructions: Arc<ash_agent::Instructions>,
}

pub(crate) struct Resources {
    pub config: Arc<AppConfig>,
    sender: mpsc::WeakSender<Queued>,
    bytes: Arc<Semaphore>,
    builtins: Option<Builtins>,
    pub(crate) extension_settings: Arc<tokio::sync::Mutex<bool>>,
    tools: Vec<Arc<dyn Tool>>,
    extensions: Vec<Arc<dyn Extension>>,
}

impl Resources {
    #[cfg(test)]
    pub fn skills(&self) -> Option<&crate::extensions::Skills> {
        self.builtins
            .as_ref()
            .map(|builtins| builtins.skills.as_ref())
    }

    pub fn new(
        config: Arc<AppConfig>,
        sender: mpsc::WeakSender<Queued>,
        bytes: Arc<Semaphore>,
        harness: Harness,
    ) -> Self {
        let Harness {
            builtins,
            tools,
            extensions,
        } = harness;
        let builtins = builtins.then(|| Builtins {
            mcp: Arc::new(crate::extensions::Mcp::new(config.clone())),
            skills: Arc::new(crate::extensions::Skills::new(config.clone())),
            instructions: Arc::new(ash_agent::Instructions::new(ash_core::user_agents_dir())),
        });
        Self {
            config,
            sender,
            bytes,
            builtins,
            extension_settings: Default::default(),
            tools,
            extensions,
        }
    }

    pub fn refresh_skills(&self) {
        if let Some(builtins) = &self.builtins {
            builtins.skills.refresh();
        }
    }

    pub fn refresh_mcp(&self) {
        if let Some(builtins) = &self.builtins {
            builtins.mcp.refresh();
        }
    }

    pub async fn close(&self) {
        *self.extension_settings.lock().await = true;
        if let Some(builtins) = &self.builtins {
            builtins.mcp.close().await;
        }
    }

    fn extensions(
        &self,
        store: &Store,
        catalog: &crate::models::SharedCatalog,
        session: &Session,
        directory: &std::path::Path,
    ) -> Vec<Arc<dyn Extension>> {
        let mut extensions: Vec<Arc<dyn Extension>> = Vec::new();
        if let Some(builtins) = &self.builtins {
            extensions.extend([
                builtins.instructions.clone() as Arc<dyn Extension>,
                Arc::new(
                    builtins
                        .skills
                        .with_profile(session.config.profile.as_ref()),
                ),
                Arc::new(builtins.mcp.with_profile(session.config.profile.as_ref())),
                Arc::new(crate::collaboration::Collaboration::new(
                    store,
                    catalog,
                    self.sender.clone(),
                    self.bytes.clone(),
                    session,
                )),
                Arc::new(crate::goals::Goals::new(
                    store.clone(),
                    self.sender.clone(),
                    self.bytes.clone(),
                    session,
                )),
            ]);
            #[cfg(target_os = "linux")]
            extensions.push(Arc::new(
                crate::agent_terminal::AgentTerminalExtension::new(
                    store.clone(),
                    directory.to_owned(),
                    &self.config.data_dir,
                ),
            ));
            #[cfg(not(target_os = "linux"))]
            let _ = directory;
        }
        extensions.extend(self.extensions.iter().cloned());
        extensions
    }

    async fn assemble_agent(
        &self,
        store: &Store,
        session: Session,
        directory: PathBuf,
        context_window: usize,
        catalog: &crate::models::SharedCatalog,
    ) -> Result<Agent> {
        let extensions = self.extensions(store, catalog, &session, &directory);
        let include_local_tools = self.builtins.is_some();
        let supplied = self.tools.clone();
        tokio::task::spawn_blocking(move || {
            crate::workspace::validate_directory(&directory)?;
            let mut tools = if include_local_tools {
                ash_tools::tools(directory.clone())?
            } else {
                Vec::new()
            };
            tools.extend(supplied);
            Ok(Agent::from_config(session.config, tools)
                .with_prompt_context(PromptContext::load(&directory)?)
                .with_max_context_tokens(context_window)
                .with_extensions(extensions))
        })
        .await
        .map_err(|error| AshError::Config(error.into()))?
    }

    pub async fn prepare_execution(
        &self,
        store: &Store,
        mut session: Session,
        environment: ExecutionEnvironment,
        models: &Models,
        history: ExecutionHistory,
        catalog: &crate::models::SharedCatalog,
    ) -> Result<PreparedExecution> {
        let route = session.config.model.as_str().to_owned();
        let model = models
            .prepare_execution_model(&route)
            .map_err(|error| AshError::Config(error.into()))?;
        let turns = store.context(history.branch_id, history.current).await?;
        if environment.role.is_bot() {
            session.config.profile = Some(Profile::builtin("bot")?);
        }
        let agent = self
            .assemble_agent(
                store,
                session,
                environment.workspace.directory,
                model.context_window,
                catalog,
            )
            .await?;
        let context = turn_context::project(
            &turns,
            history.current,
            &route,
            model.continuation_protocol,
            model.api_model,
            model.input_budget,
        )?;
        Ok(PreparedExecution {
            route,
            client: model.client,
            agent,
            context,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        App, BotAutoAccount, BotConfiguration, BotProfile, ChannelInput, ChannelTransport,
        CreateBot,
    };
    use ash_core::{
        ContextUpdate, Input, ItemId, ModelEvent, ModelRequest, ModelStream, ProjectId,
        ProtocolError, SessionId, StopReason, ToolCallId,
    };
    use serde_json::json;
    use std::{
        sync::{Mutex, OnceLock},
        time::Duration,
    };

    struct RecordingModel {
        requests: std::sync::Mutex<Vec<ModelRequest>>,
        projects: OnceLock<(ProjectId, ProjectId)>,
    }

    impl ModelClient for RecordingModel {
        fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
            let (input, items) = request.context.current().unwrap();
            let text = input.text();
            let calls = items
                .iter()
                .filter_map(|item| item.tool_call())
                .collect::<Vec<_>>();
            let tool = |name: &str, args: serde_json::Value| ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: name.into(),
                arguments: args.to_string(),
            };
            let events = if let Some((_, source)) = text.split_once("<request request_id=\"") {
                let &(allowed, denied) = self.projects.get().unwrap();
                let (id, _) = source.split_once('"').unwrap();
                match calls.len() {
                    0 => vec![tool("list_workspaces", json!({}))],
                    1 => {
                        let listed: Vec<serde_json::Value> =
                            serde_json::from_str(&calls[0].result.as_ref().unwrap().text).unwrap();
                        assert_eq!(listed.len(), 2);
                        assert!(listed.iter().any(|project| project["id"] == json!(allowed)
                            && project["new_work"] == true));
                        vec![tool("query_workspace_agents", json!({"workspace":allowed}))]
                    }
                    2 => {
                        assert!(calls[1].result.is_ok());
                        vec![
                            tool(
                                "spawn_agent",
                                json!({"name":"worker", "message":"child-only task", "request_id":id, "profile":"explore", "workspace":allowed}),
                            ),
                            tool(
                                "spawn_agent",
                                json!({"name":"denied", "message":"do not run", "request_id":id, "workspace":denied}),
                            ),
                        ]
                    }
                    4 => {
                        assert!(calls[2].result.is_ok());
                        assert!(calls[3].result.as_ref().unwrap_err().contains("forbidden"));
                        vec![]
                    }
                    count => panic!("unexpected channel tool count: {count}"),
                }
            } else if text.contains("child-only task") {
                if calls.is_empty() {
                    vec![tool("read", json!({"path":"fixture.txt"}))]
                } else {
                    assert!(calls[0]
                        .result
                        .as_ref()
                        .unwrap()
                        .text
                        .contains("authorized project content"));
                    vec![ModelEvent::Text("worker result".into())]
                }
            } else if text.contains("worker result") {
                vec![ModelEvent::Text("answer".into())]
            } else {
                vec![ModelEvent::Text("local answer".into())]
            };
            self.requests.lock().unwrap().push(request);
            Ok(Box::pin(futures::stream::iter(
                events
                    .into_iter()
                    .chain([ModelEvent::Stop(StopReason::EndTurn)])
                    .map(Ok),
            )))
        }
    }

    #[tokio::test]
    async fn channel_bot_uses_the_same_tools_and_live_project_grants_as_its_owner() {
        let data = tempfile::tempdir().unwrap();
        let allowed_dir = data.path().join("allowed");
        let denied_dir = data.path().join("denied");
        std::fs::create_dir(&allowed_dir).unwrap();
        std::fs::create_dir(&denied_dir).unwrap();
        std::fs::write(
            allowed_dir.join("fixture.txt"),
            "authorized project content",
        )
        .unwrap();
        let model = Arc::new(RecordingModel {
            requests: Mutex::new(Vec::new()),
            projects: OnceLock::new(),
        });
        let models = Models::from_config(
            serde_json::from_value(json!({"providers":{"fixture":{
                "api_key":"test", "models":{"model":{"protocol":"openai","context_window":200000}}
            }}}))
            .unwrap(),
        )
        .unwrap()
        .with_client("fixture/model", model.clone())
        .unwrap();
        let app = App::open(
            AppConfig {
                data_dir: data.path().into(),
                ..AppConfig::default()
            },
            Arc::new(models),
        )
        .await
        .unwrap();
        let allowed = app.create_project(allowed_dir.clone(), None).await.unwrap();
        let denied = app.create_project(denied_dir, None).await.unwrap();
        model.projects.set((allowed.id, denied.id)).unwrap();
        let owner = SessionId::new();
        let bot = app
            .create_bot(CreateBot {
                id: owner,
                config: BotConfiguration {
                    name: "Test Bot".into(),
                    model: None,
                    profile: BotProfile::builtin().unwrap(),
                    allowed_projects: vec![allowed.id],
                    enabled: true,
                },
            })
            .await
            .unwrap();
        app.followup(
            bot.session.session.selected_branch_id,
            ItemId::new(),
            "local request".into(),
            None,
        )
        .await
        .unwrap();
        app.drain(owner).await.unwrap();
        let account = BotAutoAccount {
            bot_id: owner,
            transport: ChannelTransport::Qq {
                app_id: "fixture".into(),
            },
        };
        let account_id = account.transport.account_id().unwrap();
        app.save_bot_auto_account(account.clone(), Some("test-secret".into()))
            .await
            .unwrap();
        let version = app.channel_credential_versions().await.unwrap();
        let input = app
            .receive_from_account(
                account,
                Some(version[&account_id].clone()),
                ChannelInput {
                    external_id: "first".into(),
                    conversation: "c2c:alice".into(),
                    sender: "alice".into(),
                    reply_context: None,
                    input: Input::user("hello"),
                },
                "Alice".into(),
            )
            .await
            .unwrap()
            .unwrap();
        let thread = app.bot(owner).await.unwrap().threads[0].session_id;
        tokio::time::timeout(Duration::from_secs(5), app.drain(thread))
            .await
            .unwrap()
            .unwrap();
        let deliveries = app.deliveries(Some(thread)).await.unwrap();
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].input_id, input.input_item_id);
        assert_eq!(deliveries[0].text, "answer");
        assert_eq!(deliveries[0].conversation, "c2c:alice");
        let sessions = app.sessions(None, Some(thread)).await.unwrap();
        assert_eq!(sessions.len(), 2);
        let worker = sessions
            .iter()
            .find(|view| view.session.parent_id == Some(thread))
            .unwrap();
        assert_eq!(worker.workspace_id, allowed.id);
        app.shutdown().await.unwrap();

        let requests = model.requests.lock().unwrap();
        let names = |request: &ModelRequest| {
            let mut names = request
                .tools
                .iter()
                .map(|tool| tool.name.clone())
                .collect::<Vec<_>>();
            names.sort_unstable();
            names
        };
        let local = requests
            .iter()
            .find(|request| request.session_id == Some(owner))
            .unwrap();
        let channel = requests
            .iter()
            .find(|request| request.session_id == Some(thread))
            .unwrap();
        assert_eq!(names(local), names(channel));
        assert_eq!(
            names(channel),
            [
                "followup_task",
                "interrupt_agent",
                "list_agents",
                "list_workspaces",
                "query_workspace_agents",
                "send_message",
                "spawn_agent",
                "wait_agent",
            ]
        );
        let worker_request = requests
            .iter()
            .find(|request| request.session_id == Some(worker.session.id))
            .unwrap();
        assert!(worker_request.context.effective_context().iter().any(|record| matches!(&record.update,
            ContextUpdate::Environment { environment } if std::path::Path::new(&environment.cwd) == allowed_dir)));
    }
}
