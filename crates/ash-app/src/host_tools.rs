//! Capabilities attached only by a trusted host. Model arguments
//! name a job or a member; they never specify provenance, commands or paths.
use crate::{
    app::request,
    background::BackgroundWork,
    plugin::{Context, Execution, Plugin},
    runtime::{Command, Queued},
    session_publication::{BranchScope, ExecutionId},
    storage::{
        agent_messages::AgentMessage,
        collaboration::{ChildRequest, ChildSource},
        Store,
    },
};
use ash_core::{
    define_tool, define_tool_with_options, AppError, AshError, CancellationToken, Input, InputMode,
    ItemId, ProjectId, SessionId, ToolContext, ToolError, ToolOptions, ToolPreview, TurnId,
};
use std::{collections::BTreeMap, future::Future, pin::Pin, sync::Arc};
use tokio::sync::{mpsc, Semaphore};
use uuid::Uuid;

type Job = Arc<
    dyn Fn(CancellationToken) -> Pin<Box<dyn Future<Output = Result<(), AshError>> + Send>>
        + Send
        + Sync,
>;

pub struct Collaboration;

#[derive(Default)]
pub struct Jobs {
    jobs: BTreeMap<String, Job>,
}

impl Jobs {
    /// Register a reusable in-process job. Its future must handle cancellation
    /// and finish cleanup before returning. Names are model-visible; no path or
    /// process command is accepted from a model.
    pub fn with_job<F, Fut>(mut self, name: String, work: F) -> Result<Self, AppError>
    where
        F: Fn(CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), AshError>> + Send + 'static,
    {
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
}

#[async_trait::async_trait]
impl Plugin for Collaboration {
    fn name(&self) -> &'static str {
        "collaboration"
    }

    fn setup(&mut self, ctx: &mut Context<'_>) -> Result<(), AshError> {
        ctx.enable_for_bot(&[]);
        Ok(())
    }

    async fn prepare(&self, ctx: &mut Execution<'_>) -> Result<(), AshError> {
        let binding = ctx.binding;
        let tools = &mut ctx.tools;
        if binding.root == binding.source.scope.session_id {
            let host = binding.clone();
            tools.push(define_tool_with_options(
                "spawn_agent",
                "Start a direct child in this session's bound workspace, or select an \
                 explicitly allowed workspace by project ID.",
                ToolOptions::with_preview(|input| ToolPreview::fields(input, &["name", "task"])),
                move |ctx, args: SpawnArgs| {
                    let host = host.clone();
                    async move { host.spawn(ctx, args).await }
                },
            )?);
            let host = binding.clone();
            tools.push(define_tool_with_options(
                "followup_task",
                "Queue a new task for your direct child after its current execution. \
                 Preserves context.",
                ToolOptions::with_preview(|input| ToolPreview::fields(input, &["message"])),
                move |ctx, args: Followup| {
                    let host = host.clone();
                    async move {
                        let send = SendArgs {
                            target: Some(args.target),
                            message: args.message,
                        };
                        host.send(ctx, send, InputMode::Followup).await
                    }
                },
            )?);
            let host = binding.clone();
            tools.push(define_tool_with_options(
                "interrupt_agent",
                "Cancel a direct child's current execution and wait for it to end. Does not \
                 discard queued work or close its terminals.",
                ToolOptions::with_preview(|input| ToolPreview::fields(input, &["target"])),
                move |ctx, args: Target| {
                    let host = host.clone();
                    async move { host.wait(ctx, args.target, true).await }
                },
            )?);
        }
        let host = binding.clone();
        tools.push(define_tool_with_options(
            "wait_agent",
            "Wait up to 30 seconds for the target's active or queued execution to end. \
             Specify a direct child ID, or your parent ID if you are a child. Reports \
             arrive separately.",
            ToolOptions::with_preview(|input| ToolPreview::fields(input, &["target"])),
            move |ctx, args: Target| {
                let host = host.clone();
                async move { host.wait(ctx, args.target, false).await }
            },
        )?);
        let host = binding.clone();
        tools.push(define_tool(
            "list_agents",
            "List yourself and your direct collaboration relationships, including \
             agent_id, workspace and status.",
            move |ctx, _: Empty| {
                let host = host.clone();
                async move {
                    host.check(&ctx)?;
                    host.agents(None).await.map_err(tool_error)
                }
            },
        )?);
        let host = binding.clone();
        tools.push(define_tool(
            "list_workspaces",
            "List the current and authorized workspace project IDs, directories and names.",
            move |ctx, _: Empty| {
                let host = host.clone();
                async move {
                    host.check(&ctx)?;
                    host.workspaces().await.map_err(tool_error)
                }
            },
        )?);
        let host = binding.clone();
        tools.push(define_tool_with_options(
            "query_workspace_agents",
            "List visible agents in an authorized workspace in this collaboration tree.",
            ToolOptions::with_preview(|input| ToolPreview::fields(input, &["workspace"])),
            move |ctx, args: Workspace| {
                let host = host.clone();
                async move {
                    host.check(&ctx)?;
                    host.agents(Some(args.workspace)).await.map_err(tool_error)
                }
            },
        )?);
        let host = binding.clone();
        tools.push(define_tool_with_options(
            "send_message",
            "Send a message to a direct child, or omit target to message your parent. \
             The recipient reads it at the next model request or starts if idle.",
            ToolOptions::with_preview(|input| ToolPreview::fields(input, &["message"])),
            move |ctx, args: SendArgs| {
                let host = host.clone();
                async move { host.send(ctx, args, InputMode::Steer).await }
            },
        )?);
        Ok(())
    }
}

#[async_trait::async_trait]
impl Plugin for Jobs {
    fn name(&self) -> &'static str {
        "jobs"
    }

    async fn prepare(&self, ctx: &mut Execution<'_>) -> Result<(), AshError> {
        if !ctx.bot && !self.jobs.is_empty() {
            let tools = &mut ctx.tools;
            let binding = ctx.binding.clone();
            let jobs = self.jobs.clone();
            let names = self
                .jobs
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            let desc = format!(
                "Start a registered local background job. Available jobs: {names}. \
                 Returns immediately with its task ID."
            );
            tools.push(define_tool_with_options(
                "start_background_task",
                &desc,
                ToolOptions::with_preview(|input| ToolPreview::fields(input, &["job"])),
                move |ctx, args: JobArgs| {
                    let job = jobs.get(&args.job).cloned();
                    let host = binding.clone();
                    async move { host.background(ctx, args.job, job).await }
                },
            )?);
        }
        Ok(())
    }
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Target {
    target: SessionId,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Followup {
    target: SessionId,
    message: String,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Workspace {
    workspace: ProjectId,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SpawnArgs {
    name: String,
    task: String,
    workspace: Option<ProjectId>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SendArgs {
    target: Option<SessionId>,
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
    pub(crate) fn check(&self, ctx: &ToolContext) -> Result<Uuid, ToolError> {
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
        let receipt = self
            .store
            .create_child(
                ChildRequest {
                    source: self.source,
                    child: SessionId::from(Uuid::new_v5(&call, b"flat-child")),
                    input_item: ItemId::from(Uuid::new_v5(&call, b"flat-child-input")),
                    name: args.name,
                    input: Input::user(args.task),
                    workspace: args.workspace,
                },
                self.route.clone(),
                self.child_models.clone(),
                None,
            )
            .await
            .map_err(tool_error)?;
        Ok(serde_json::json!({"agent_id": receipt.scope.session_id, "input_id": receipt.input_item}).to_string())
    }

    async fn send(
        &self,
        ctx: ToolContext,
        args: SendArgs,
        mode: InputMode,
    ) -> Result<String, ToolError> {
        let call = self.check(&ctx)?;
        let target = match args.target {
            Some(target) => target,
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
                mode,
                self.route.clone(),
                None,
            )
            .await
            .map_err(tool_error)?;
        Ok(serde_json::json!({"input_id": input_item}).to_string())
    }

    async fn wait(
        self,
        ctx: ToolContext,
        target: SessionId,
        interrupt: bool,
    ) -> Result<String, ToolError> {
        use crate::session_publication::{Delivery, Event};
        self.check(&ctx)?;
        let ready =
            |reason| Ok(serde_json::json!({"agent_id":target, "reason":reason}).to_string());
        let Some(mut watch) = self
            .observe_agent(target, interrupt)
            .await
            .map_err(tool_error)?
        else {
            return ready("idle");
        };
        let timeout = tokio::time::sleep(std::time::Duration::from_secs(30));
        tokio::pin!(timeout);
        loop {
            tokio::select! {
                () = ctx.cancellation.cancelled() => return Err(ToolError::Cancelled),
                () = &mut timeout => return ready("timeout"),
                delivery = watch.stream.recv() => {
                    let Some(Delivery::Batch(batch)) = delivery else {
                        return Err(ToolError::Execution("Agent subscription closed".into()));
                    };
                    for event in batch.events.iter() {
                        match event {
                            Event::ExecutionUpdated(None,..) => return ready("finished"),
                            Event::QueueUpdated(q) if !interrupt && q.paused => return ready("paused"),
                            _ => {}
                        }
                    }
                }
            }
        }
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

pub(crate) fn tool_error(error: AshError) -> ToolError {
    match error {
        AshError::Cancelled => ToolError::Cancelled,
        AshError::App(kind) => ToolError::Execution(kind.to_string()),
        _ => ToolError::Execution("The host could not complete this operation".into()),
    }
}

#[cfg(test)]
#[path = "host_tools_tests.rs"]
mod tests;
