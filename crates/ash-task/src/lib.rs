//! Shared work for a root and its children. Assignment alone never starts an agent.
use ash_app::{
    plugin::{Context, Continuation, Execution, IdleContext, IdleReason, Plugin, Storage},
    session_publication::{ErrorInfo, ExecutionOutcome},
};
use ash_core::{
    define_tool, AppError, AshError, BranchId, SessionId, ToolContext, ToolError, ToolOutput,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

pub struct TaskPlugin;

#[derive(Serialize, Deserialize)]
struct Task {
    id: NonZeroU32,
    title: String,
    description: Option<String>,
    parent_id: Option<NonZeroU32>,
    owner: Option<SessionId>,
    #[serde(flatten)]
    state: Status,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Status {
    Pending,
    InProgress { branch_id: BranchId },
    Blocked { reason: String },
    Completed,
    Cancelled,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Create {
    title: String,
    description: Option<String>,
    parent_id: Option<NonZeroU32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Get {
    id: NonZeroU32,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct List {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Update {
    id: NonZeroU32,
    change: Change,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    Start,
    Complete,
    Block {
        reason: String,
    },
    Cancel,
    Assign {
        owner: SessionId,
    },
    Edit {
        title: String,
        description: Option<String>,
    },
}

#[derive(Serialize)]
struct Board(Vec<Task>);

fn invalid(message: &str) -> ToolError {
    ToolError::Execution(message.into())
}

fn error(e: AshError) -> ToolError {
    match e {
        AshError::Cancelled => ToolError::Cancelled,
        AshError::App(AppError::Conflict) => {
            invalid("Task list changed. Read task_list before retrying.")
        }
        _ => invalid(&e.to_string()),
    }
}

fn required(value: String) -> Result<String, ToolError> {
    if value.trim().is_empty() {
        return Err(invalid("Task title or blocking reason cannot be blank"));
    }
    Ok(value)
}

impl Board {
    fn get(&self, id: NonZeroU32) -> Result<&Task, ToolError> {
        self.0
            .get((id.get() - 1) as usize)
            .ok_or_else(|| invalid("Unknown task id"))
    }

    fn create(&mut self, input: Create) -> Result<&Task, ToolError> {
        if let Some(parent) = input.parent_id {
            if self.get(parent)?.closed() {
                return Err(invalid("Parent task is closed"));
            }
        }
        let id = NonZeroU32::try_from((self.0.len() + 1) as u32)
            .map_err(|_| invalid("Task list full"))?;
        self.0.push(Task {
            id,
            title: required(input.title)?,
            description: input.description,
            parent_id: input.parent_id,
            owner: None,
            state: Status::Pending,
        });
        Ok(&self.0[id.get() as usize - 1])
    }

    fn update(
        &mut self,
        input: Update,
        caller: SessionId,
        root: SessionId,
        branch_id: BranchId,
    ) -> Result<&Task, ToolError> {
        let Update { id, change } = input;
        if matches!(change, Change::Complete | Change::Cancel)
            && self
                .0
                .iter()
                .any(|t| t.parent_id == Some(id) && !t.closed())
        {
            return Err(invalid("Resolve open child tasks first"));
        }
        let task = self
            .0
            .get_mut((id.get() - 1) as usize)
            .ok_or_else(|| invalid("Unknown task id"))?;
        if task.closed() {
            return Err(invalid("Task is closed"));
        }
        if caller != root
            && task.owner != Some(caller)
            && !(task.owner.is_none() && matches!(change, Change::Start))
        {
            return Err(invalid("Only the owner or root can change this task"));
        }
        match change {
            Change::Start => {
                if task.owner.is_some_and(|owner| owner != caller) {
                    return Err(invalid("Task belongs to another agent"));
                }
                task.owner = Some(caller);
                task.state = Status::InProgress { branch_id };
            }
            Change::Complete => task.state = Status::Completed,
            Change::Block { reason } => {
                task.state = Status::Blocked {
                    reason: required(reason)?,
                }
            }
            Change::Cancel => task.state = Status::Cancelled,
            Change::Assign { owner } => {
                if caller != root {
                    return Err(invalid("Only the root can assign tasks"));
                }
                task.owner = Some(owner);
                task.state = Status::Pending;
            }
            Change::Edit { title, description } => {
                task.title = required(title)?;
                task.description = description;
            }
        }
        Ok(task)
    }
}

impl Task {
    fn closed(&self) -> bool {
        matches!(self.state, Status::Completed | Status::Cancelled)
    }
}

enum Operation {
    Create(Create),
    Update(Update),
    List,
}

// Fixed-width keys keep task ids in numeric order in storage snapshots.
fn key(id: NonZeroU32) -> String {
    format!("{id:010}")
}

async fn execute(
    storage: Storage,
    root: SessionId,
    branch_id: BranchId,
    ctx: ToolContext,
    op: Operation,
) -> Result<ToolOutput, ToolError> {
    let storage = storage.for_tool(&ctx).map_err(error)?;
    let state = storage.snapshot().await.map_err(error)?;
    let mut board = Board(state.values().map_err(error)?);
    let task = match op {
        Operation::List => return ToolOutput::json(&board),
        Operation::Create(input) => board.create(input)?,
        Operation::Update(input) => {
            if let Change::Assign { owner } = input.change {
                if !storage.is_member(owner).await.map_err(error)? {
                    return Err(invalid("Unknown task owner"));
                }
            }
            board.update(input, ctx.session_id, root, branch_id)?
        }
    };
    let output = ToolOutput::json(task)?;
    storage
        .put_if_unchanged(&state, &key(task.id), task)
        .await
        .map_err(error)?;
    Ok(output)
}

#[async_trait::async_trait]
impl Plugin for TaskPlugin {
    fn name(&self) -> &'static str {
        "task"
    }

    fn setup(&mut self, ctx: &mut Context<'_>) -> Result<(), AshError> {
        ctx.on_idle(Self::on_idle);
        Ok(())
    }

    async fn prepare(&self, ctx: &mut Execution<'_>) -> Result<(), AshError> {
        let root = ctx.root_id();
        let branch = ctx.branch_id();
        let store = ctx.root();
        ctx.tool(define_tool(
            "task_create",
            "Create pending work on the shared task list for multi-step work. \
             Call task_update with start to claim it.",
            move |ctx, args: Create| {
                execute(store.clone(), root, branch, ctx, Operation::Create(args))
            },
        )?);
        let store = ctx.root();
        ctx.tool(define_tool(
            "task_update",
            "Start or resume a task, edit, assign, complete, cancel, or block it. \
             In-progress tasks continue automatically. Block before waiting for user input. \
             Assigning does not wake another agent.",
            move |ctx, args: Update| {
                execute(store.clone(), root, branch, ctx, Operation::Update(args))
            },
        )?);
        let store = ctx.root();
        ctx.tool(define_tool(
            "task_get",
            "Read one task by id.",
            move |ctx, args: Get| {
                let store = store.clone();
                async move {
                    let task = store
                        .for_tool(&ctx)
                        .map_err(error)?
                        .get::<Task>(&key(args.id))
                        .await
                        .map_err(error)?
                        .ok_or_else(|| invalid("Unknown task id"))?;
                    ToolOutput::json(&task)
                }
            },
        )?);
        let store = ctx.root();
        ctx.tool(define_tool(
            "task_list",
            "List all tasks shared with this session's collaborators.",
            move |ctx, _: List| execute(store.clone(), root, branch, ctx, Operation::List),
        )?);
        Ok(())
    }
}

impl TaskPlugin {
    async fn on_idle(ctx: IdleContext) -> Result<Option<Continuation>, AshError> {
        use ExecutionOutcome::*;
        if !matches!(
            ctx.reason,
            IdleReason::Recovered
                | IdleReason::Resumed
                | IdleReason::Finished(
                    Done | MaxTokens
                        | Interrupted
                        | Failed(ErrorInfo::Interrupted | ErrorInfo::Timeout)
                )
        ) {
            return Ok(None);
        }
        let board = Board(ctx.root.values()?);
        let active = Status::InProgress {
            branch_id: ctx.branch_id,
        };
        let ids: Vec<_> = board
            .0
            .iter()
            .filter(|t| t.owner == Some(ctx.session_id) && t.state == active)
            .map(|t| t.id.to_string())
            .collect();
        if ids.is_empty() {
            return Ok(None);
        }
        if ctx.attempt >= 3 {
            tracing::warn!(session = %ctx.session_id, "task continuation limit reached");
            return Ok(None);
        }
        Ok(Some(Continuation::new(format!(
            "Check task_list and current results before continuing your in-progress tasks ({}). \
             Verify effects before repeating any action. Mark finished work complete or block \
             with a reason if waiting for user input.",
            ids.join(", ")
        ))))
    }
}
