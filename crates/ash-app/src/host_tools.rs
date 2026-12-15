//! Capabilities attached only by a trusted host. Model arguments
//! name a job or a member; they never specify provenance, commands or paths.
use crate::{
    app::request,
    background::BackgroundWork,
    runtime::{Command, Queued},
    session_publication::{BranchScope, ExecutionId},
    storage::{
        agent_messages::AgentMessage,
        collaboration::{ChildRequest, ChildSource},
        Store,
    },
};
use ash_core::{
    define_tool, AppError, AshError, CancellationToken, Input, ItemId, SessionId, Tool,
    ToolContext, ToolError, TurnId,
};
use std::{collections::BTreeMap, future::Future, pin::Pin, sync::Arc};
use tokio::sync::{mpsc, Semaphore};
use uuid::Uuid;

type Job = Arc<
    dyn Fn(CancellationToken) -> Pin<Box<dyn Future<Output = Result<(), AshError>> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone, Default)]
pub struct HostTools {
    collaboration: bool,
    jobs: BTreeMap<String, Job>,
}

impl HostTools {
    pub fn with_collaboration(mut self) -> Self {
        self.collaboration = true;
        self
    }

    /// Register a reusable in-process job. Its future must handle cancellation
    /// and finish cleanup before returning. Names are model-visible; no path or
    /// process command is accepted from a model.
    pub fn with_job<F, Fut>(mut self, name: String, work: F) -> Result<Self, AppError>
    where
        F: Fn(CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), AshError>> + Send + 'static,
    {
        if self.jobs.len() >= 16 || name.len() > 80 {
            return Err(AppError::PayloadTooLarge);
        }
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err(AppError::Conflict);
        }
        if self.jobs.contains_key(&name) {
            return Err(AppError::Conflict);
        }
        self.jobs
            .insert(name, Arc::new(move |token| Box::pin(work(token))));
        Ok(self)
    }

    pub(crate) fn without_jobs(&self) -> Self {
        Self {
            collaboration: self.collaboration,
            jobs: BTreeMap::new(),
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.collaboration || !self.jobs.is_empty()
    }

    pub(crate) fn bind(&self, binding: Binding) -> Result<Vec<Arc<dyn Tool>>, ToolError> {
        let mut tools = Vec::new();
        if self.collaboration {
            if binding.root == binding.source.scope.session_id {
                let host = binding.clone();
                tools.push(define_tool(
                    "spawn_agent",
                    "Start a direct child in this session's bound workspace, or select an explicitly allowed workspace by project ID.",
                    move |ctx, args: SpawnArgs| {
                        let host = host.clone();
                        async move { host.spawn(ctx, args).await }
                    },
                )?);
            }
            let host = binding.clone();
            tools.push(define_tool("send_message", "Send a message to a direct child, or omit target to message your parent. The recipient reads it at the next model request or starts if idle.", move |ctx, args: SendArgs| {
                let host = host.clone();
                async move { host.send(ctx, args).await }
            })?);
        }
        if !self.jobs.is_empty() {
            let jobs = self.jobs.clone();
            let desc = format!("Start a registered local background job. Available jobs: {}. Returns immediately with its task ID.", self.jobs.keys().map(String::as_str).collect::<Vec<_>>().join(", "));
            tools.push(define_tool(
                "start_background_task",
                &desc,
                move |ctx, args: JobArgs| {
                    let job = jobs.get(&args.job).cloned();
                    let host = binding.clone();
                    async move { host.background(ctx, args.job, job).await }
                },
            )?);
        }
        Ok(tools)
    }
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SpawnArgs {
    name: String,
    task: String,
    workspace: Option<String>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SendArgs {
    target: Option<String>,
    message: String,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct JobArgs {
    job: String,
}

#[derive(Clone)]
pub(crate) struct Endpoint {
    pub sender: mpsc::WeakSender<Queued>,
    pub bytes: Arc<Semaphore>,
}

#[derive(Clone)]
pub(crate) struct Binding {
    pub store: Store,
    pub source: ChildSource,
    pub execution: ExecutionId,
    pub root: SessionId,
    pub route: Arc<str>,
    pub child_models: Option<crate::models::SharedCatalog>,
    pub endpoint: Endpoint,
}

impl Binding {
    fn check(&self, ctx: &ToolContext) -> Result<Uuid, ToolError> {
        if ctx.cancellation.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        if ctx.session_id != self.source.scope.session_id
            || ctx.turn_id != TurnId::from(self.execution.0)
        {
            return Err(tool_error(AppError::Forbidden.into()));
        }
        Ok(ctx.part_id.into())
    }

    async fn spawn(&self, ctx: ToolContext, args: SpawnArgs) -> Result<String, ToolError> {
        let call = self.check(&ctx)?;
        let workspace = args
            .workspace
            .map(|workspace| {
                workspace
                    .parse()
                    .map_err(|_| ToolError::Execution("Invalid workspace project ID".into()))
            })
            .transpose()?;
        let receipt = self
            .store
            .create_child(
                ChildRequest {
                    source: self.source,
                    child: SessionId::from(Uuid::new_v5(&call, b"flat-child")),
                    input_item: ItemId::from(Uuid::new_v5(&call, b"flat-child-input")),
                    name: args.name,
                    input: Input::user(args.task),
                    workspace,
                },
                self.route.clone(),
                self.child_models.clone(),
                None,
            )
            .await
            .map_err(tool_error)?;
        Ok(serde_json::json!({"agent_id": receipt.scope.session_id, "input_id": receipt.input_item}).to_string())
    }

    async fn send(&self, ctx: ToolContext, args: SendArgs) -> Result<String, ToolError> {
        let call = self.check(&ctx)?;
        let target = match args.target {
            Some(target) => target
                .parse()
                .map_err(|_| ToolError::Execution("Invalid target Agent ID".into()))?,
            None if self.root != self.source.scope.session_id => self.root,
            None => {
                return Err(ToolError::Execution(
                    "Specify a direct child Agent ID".into(),
                ))
            }
        };
        let target = self.store.session(target).await.map_err(tool_error)?;
        let input_item = ItemId::from(Uuid::new_v5(&call, b"flat-agent-message"));
        self.store
            .send_agent_message(
                AgentMessage {
                    source: self.source,
                    target: BranchScope {
                        session_id: target.id,
                        branch_id: target.selected_branch_id,
                    },
                    input_item,
                    input: Input::user(args.message),
                },
                self.route.clone(),
                None,
            )
            .await
            .map_err(tool_error)?;
        Ok(serde_json::json!({"input_id": input_item}).to_string())
    }

    async fn background(
        &self,
        ctx: ToolContext,
        name: String,
        job: Option<Job>,
    ) -> Result<String, ToolError> {
        self.check(&ctx)?;
        let job = job.ok_or_else(|| ToolError::Execution("Unknown registered job".into()))?;
        let sender = self
            .endpoint
            .sender
            .upgrade()
            .ok_or_else(|| tool_error(AppError::StorageUnavailable.into()))?;
        let work: BackgroundWork = Box::new(move |cancel| job(cancel));
        let scope = self.source.scope;
        let source = self.source.item;
        let execution = self.execution;
        let id = request(&sender, &self.endpoint.bytes, name.len(), move |reply| {
            Command::StartBackground {
                scope,
                title: name,
                work,
                origin: Some((execution, source)),
                reply,
            }
        })
        .await
        .map_err(tool_error)?;
        Ok(serde_json::json!({"task_id": id}).to_string())
    }
}

fn tool_error(error: AshError) -> ToolError {
    match error {
        AshError::Cancelled => ToolError::Cancelled,
        AshError::App(kind) => ToolError::Execution(kind.to_string()),
        _ => ToolError::Execution("The host could not complete this operation".into()),
    }
}

#[cfg(test)]
#[path = "host_tools_tests.rs"]
mod tests;
