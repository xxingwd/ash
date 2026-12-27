//! Bot-only project management tools backed by host-provided project operations.
use ash_app::plugin::{Context, Execution, Plugin};
use ash_app::GitBranch;
use ash_core::{define_tool, AshError, ProjectId, SessionId, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

pub struct ProjectManagement;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectArgs {
    project_id: ProjectId,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateAgent {
    project_id: ProjectId,
    name: String,
    task: String,
    #[serde(default)]
    git_branch: GitBranch,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AssignTask {
    agent_id: SessionId,
    message: String,
}

#[async_trait::async_trait]
impl Plugin for ProjectManagement {
    fn name(&self) -> &'static str {
        "project_management"
    }

    fn setup(&mut self, ctx: &mut Context<'_>) -> Result<(), AshError> {
        ctx.enable_project_reports();
        ctx.enable_for_bot(&[
            "list_projects",
            "list_project_agents",
            "create_project_agent",
            "assign_task",
        ]);
        Ok(())
    }

    async fn prepare(&self, ctx: &mut Execution<'_>) -> Result<(), AshError> {
        let Some(projects) = ctx.projects() else {
            return Ok(());
        };
        let p = projects.clone();
        ctx.tool(define_tool(
            "list_projects",
            "List the allowed business projects this Bot can manage.",
            move |ctx, _: Empty| {
                let projects = p.clone();
                async move { ToolOutput::json(&projects.list(ctx).await?) }
            },
        )?);
        let p = projects.clone();
        ctx.tool(define_tool(
            "list_project_agents",
            "List agents created by this Bot in an allowed project.",
            move |ctx, args: ProjectArgs| {
                let projects = p.clone();
                async move { ToolOutput::json(&projects.agents(ctx, args.project_id).await?) }
            },
        )?);
        let p = projects.clone();
        ctx.tool(define_tool(
            "create_project_agent",
            "Create an independent project root with an initial task, optionally in a new Git branch worktree. Returns an enqueue receipt, not a result. An execution report arrives separately, keyed by input_id.",
            move |ctx, args: CreateAgent| {
                let projects = p.clone();
                async move {
                    ToolOutput::json(
                        &projects
                            .create(
                                ctx,
                                args.project_id,
                                args.name,
                                args.task,
                                args.git_branch,
                            )
                            .await?,
                    )
                }
            },
        )?);
        ctx.tool(define_tool(
            "assign_task",
            "Queue a follow-up for an independent project agent created by this Bot. Wait for a separate execution report matching the receipt input_id; do not poll.",
            move |ctx, args: AssignTask| {
                let projects = projects.clone();
                async move {
                    ToolOutput::json(&projects.assign(ctx, args.agent_id, args.message).await?)
                }
            },
        )?);
        Ok(())
    }
}
