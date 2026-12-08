//! Host operation acceptance ledger, not an execution scheduler.
use super::{db, decode, encode, Result, StopCompletion, Store};
use crate::{
    models::SharedCatalog,
    operations::{invocation_ref, DeliveryMode, HostAction, HostOperation, OperationReceipt},
    AgentReceipt, AgentTask, CreateAgent, Project, Session,
};
use ash_core::{
    AppError, AshError, CancellationToken, ItemId, ItemRef, MessageSource, ProjectId, Reference,
    SessionId, ToolContext, TurnHead, TurnId, TurnRef,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::path::PathBuf;
use tokio::sync::OwnedSemaphorePermit;

pub(super) fn validate_source(c: &Connection, source: &ItemRef) -> Result<()> {
    if source.content_index.is_some() {
        return Err(AppError::Forbidden.into());
    }
    let accepted=c.query_row(
        "SELECT EXISTS(SELECT 1 FROM items WHERE id=?1 AND session_id=?2 AND kind='message'
         AND json_type(body,'$.submission')='object' AND json_extract(body,'$.source.kind')!='assistant')",
        params![source.item_id.to_string(),source.session_id.to_string()],|row|row.get::<_,bool>(0),
    ).map_err(db)?;
    if !accepted {
        return Err(AppError::Forbidden.into());
    }
    Ok(())
}
pub(super) fn replay(
    c: &Connection,
    operation: &HostOperation,
) -> Result<Option<OperationReceipt>> {
    let saved = c.query_row(
        "SELECT request,receipt FROM host_operations WHERE owner_session=?1 AND operation_id=?2",
        params![operation.source.session_id.to_string(), operation.id.0.to_string()],
        |row| Ok((decode::<serde_json::Value>(row.get(0)?)?, decode::<OperationReceipt>(row.get(1)?)?))
    ).optional().map_err(db)?;
    match saved {
        Some((request, receipt)) if request == serde_json::to_value(operation).map_err(db)? => {
            Ok(Some(receipt))
        }
        Some(_) => Err(AppError::Conflict.into()),
        None => Ok(None),
    }
}
pub(super) fn record(
    tx: &Transaction<'_>,
    operation: &HostOperation,
    receipt: &OperationReceipt,
) -> Result<()> {
    validate_source(tx, &operation.source)?;
    tx.execute(
        "INSERT INTO host_operations(owner_session,operation_id,request,receipt) VALUES(?1,?2,?3,?4)",
        params![operation.source.session_id.to_string(), operation.id.0.to_string(), encode(operation)?, encode(receipt)?]
    ).map_err(db)?;
    Ok(())
}
fn host_owner(c: &Connection, flags: &super::LiveControl, source: &ItemRef) -> Result<Session> {
    let owner = super::get_session(c, source.session_id)?;
    if flags.is_stopping(&owner) {
        return Err(AppError::Busy.into());
    }
    validate_source(c, source)?;
    Ok(owner)
}

fn replay_input(c: &Connection, operation: &HostOperation) -> Result<Option<AgentReceipt>> {
    replay(c, operation)?
        .map(|receipt| match receipt {
            OperationReceipt::Input(receipt) => Ok(receipt),
            _ => Err(AppError::Conflict.into()),
        })
        .transpose()
}

fn authorize_host_work(c: &Connection, owner: SessionId) -> Result<()> {
    if super::dispatch::state(c, owner)?.is_paused()
        || super::bots::bot_enabled(c, owner)? == Some(false)
    {
        return Err(AppError::Busy.into());
    }
    Ok(())
}

fn authorize_workspace(c: &Connection, root: SessionId, workspace: ProjectId) -> Result<Project> {
    if !super::bots::workspace_allowed(c, root, workspace)? {
        return Err(AppError::Forbidden.into());
    }
    super::get_project(c, workspace)
}

fn authorize_request(c: &Connection, owner: SessionId, request: Option<ItemId>) -> Result<()> {
    if super::bots::bot_enabled(c, owner)?.is_some() {
        if let Some(request) = request {
            if super::bots::input_owner(c, request)? != owner {
                return Err(AppError::Forbidden.into());
            }
        } else if super::bots::bot_thread_owner(c, owner)?.is_some() {
            return Err(AshError::Config(
                "Channel delegation requires the original request_id".into(),
            ));
        }
    } else if request.is_some() {
        return Err(AppError::Forbidden.into());
    }
    Ok(())
}

pub(crate) struct ToolChild {
    pub request: CreateAgent,
    pub workspace: Option<ProjectId>,
    pub spec: serde_json::Value,
    pub preflight: Option<PathBuf>,
}

fn tool_workspace(c: &Connection, owner: &Session, workspace: ProjectId) -> Result<Project> {
    if super::bots::bot_enabled(c, owner.id)?.is_none()
        && super::workspaces::project_in(c, owner.id)? != workspace
    {
        return Err(AppError::Forbidden.into());
    }
    authorize_workspace(c, owner.root_id, workspace)
}

fn child_session(
    c: &Connection,
    owner: &Session,
    id: SessionId,
    request: &CreateAgent,
    catalog: &SharedCatalog,
) -> Result<Session> {
    let child_model: Option<String> = c
        .query_row(
            "SELECT value FROM preferences WHERE key='child_model'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(db)?;
    let profile = ash_agent::Profile::builtin(
        request
            .profile
            .unwrap_or(crate::AgentProfile::Default)
            .name(),
    )?;
    let catalog = catalog.read();
    let model = child_model
        .as_deref()
        .filter(|model| catalog.models.context_window(model).is_ok())
        .unwrap_or(&catalog.selected);
    catalog
        .models
        .context_window(model)
        .map_err(|error| AshError::Config(error.into()))?;
    Ok(Session {
        name: request.name.trim().into(),
        parent_id: Some(owner.id),
        root_id: owner.root_id,
        ..super::new_root(id, owner.project_id, model, profile)
    })
}

impl Store {
    pub(crate) async fn read_host_source(&self, source: ItemRef) -> Result<Session> {
        let control = self.control.clone();
        self.read(move |c| host_owner(c, &control.read(), &source))
            .await
    }
    /// Persist the exact target and pause before signalling cancellation. Replays
    /// can join their own cleanup but cannot pause or cancel a replacement Turn.
    pub(crate) async fn interrupt_host(
        &self,
        operation: HostOperation,
    ) -> Result<Option<CancellationToken>> {
        let HostAction::Interrupt { target } = operation.action else {
            return Err(AppError::Conflict.into());
        };
        let store = self.clone();
        self.call(move |c| {
            let mut flags = store.control.write();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            let tx = c.transaction().map_err(db)?;
            let owner = host_owner(&tx, &flags, &operation.source)?;
            if let Some(receipt) = replay(&tx, &operation)? {
                return match receipt {
                    OperationReceipt::Interrupted { .. } => Ok(flags
                        .stop_settled
                        .get(&target)
                        .filter(|completion| completion.host_interrupt == Some(operation.id))
                        .map(|completion| completion.settled.clone())),
                    _ => Err(AppError::Conflict.into()),
                };
            }
            let child = super::get_session(&tx, target)?;
            if owner.parent_id.is_some() || child.parent_id != Some(owner.id) {
                return Err(AppError::Forbidden.into());
            }
            if flags.is_stopping(&child) {
                return Err(AppError::Busy.into());
            }
            let branch = super::transactions::get_branch(&tx, child.selected_branch_id)?;
            let execution = match branch.head {
                Some(TurnHead::Running { turn_id }) => Some(TurnRef {
                    session_id: target,
                    turn_id,
                }),
                _ => None,
            };
            super::dispatch::pause_scope(&tx, &child)?;
            record(
                &tx,
                &operation,
                &OperationReceipt::Interrupted {
                    target,
                    execution: execution.clone(),
                },
            )?;
            tx.commit().map_err(db)?;
            store
                .goal_drivers
                .lock()
                .disarm(owner.id, crate::GoalDisarmReason::Stop);
            if let Some(execution) = execution {
                store.execution_cancellation(execution.turn_id).cancel();
            }
            flags.stop_settled.insert(
                target,
                StopCompletion {
                    host_interrupt: Some(operation.id),
                    ..Default::default()
                },
            );
            Ok(Some(store.track_committed_stop(
                &mut flags,
                target,
                [target],
            )))
        })
        .await
    }
    /// Check permission before touching the filesystem. Only the writer can accept new work.
    pub(crate) async fn host_workspace_preflight(
        &self,
        operation: HostOperation,
    ) -> Result<Option<PathBuf>> {
        let control = self.control.clone();
        self.read(move |c| {
            let owner = host_owner(c, &control.read(), &operation.source)?;
            let HostAction::CreateInWorkspace { workspace, .. } = operation.action else {
                return Err(AppError::Conflict.into());
            };
            if replay_input(c, &operation)?.is_some() {
                return Ok(None);
            }
            if owner.parent_id.is_some() {
                return Err(AppError::Forbidden.into());
            }
            authorize_host_work(c, owner.id)?;
            let project = authorize_workspace(c, owner.root_id, workspace)?;
            Ok(Some(project.directory))
        })
        .await
    }

    pub(crate) async fn create_host(
        &self,
        operation: HostOperation,
        checked_directory: Option<PathBuf>,
        catalog: SharedCatalog,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Result<AgentReceipt> {
        let store = self.clone();
        self.call(move |c| {
            let _permit = permit;
            let flags = store.control.read();
            let tx = c.transaction().map_err(db)?;
            let owner = host_owner(&tx, &flags, &operation.source)?;
            if let Some(receipt) = replay_input(&tx, &operation)? {
                return Ok(receipt);
            }
            let (request, workspace) = match &operation.action {
                HostAction::Create(request) => (request, None),
                HostAction::CreateInWorkspace { request, workspace } => (request, Some(*workspace)),
                _ => return Err(AppError::Conflict.into()),
            };
            if owner.parent_id.is_some() {
                return Err(AppError::Forbidden.into());
            }
            let name = request.name.trim();
            if name.is_empty() {
                return Err(AshError::Config("agent name must not be empty".into()));
            }
            request.input.validate()?;
            authorize_host_work(&tx, owner.id)?;
            let workspace_id = match workspace {
                Some(workspace) => workspace,
                None => super::workspaces::project_in(&tx, owner.id)?,
            };
            let project = authorize_workspace(&tx, owner.root_id, workspace_id)?;
            if workspace.is_some() && checked_directory.as_ref() != Some(&project.directory) {
                return Err(AppError::Conflict.into());
            }
            authorize_request(&tx, owner.id, request.request_id)?;
            let receipt = AgentReceipt {
                agent_id: SessionId::from(operation.identity("child")),
                input_item_id: ItemId::from(operation.identity("input")),
            };
            let value = child_session(&tx, &owner, receipt.agent_id, request, &catalog)?;
            let spec =
                serde_json::to_value(request).map_err(|error| AshError::Config(error.into()))?;
            let initial = (receipt.input_item_id, request.input.clone());
            let channel_request = request.request_id;
            super::requests::create_in(
                &tx,
                value,
                super::requests::AgentCreation {
                    source: Reference::Item {
                        target: operation.source.clone(),
                    },
                    spec,
                    initial,
                    request: channel_request,
                    operation: Some(operation),
                    workspace,
                },
            )?;
            tx.commit().map_err(db)?;
            store.input_changes.notify_session(owner.id);
            store.notify_input(receipt.agent_id, true);
            Ok(receipt)
        })
        .await
    }

    /// Atomically validate and accept a host delivery, including its replay ledger.
    pub(crate) async fn deliver_host(
        &self,
        operation: HostOperation,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<crate::AgentReceipt> {
        let store = self.clone();
        self.call(move |c| {
            let _permit = permit;
            let guard = store.control.read();
            let tx = c.transaction().map_err(db)?;
            let owner = host_owner(&tx, &guard, &operation.source)?;
            if let Some(receipt) = replay_input(&tx, &operation)? {
                return Ok(receipt);
            }
            let HostAction::Deliver { target, task, mode } = &operation.action else {
                return Err(AppError::Conflict.into());
            };
            task.input.validate()?;
            let target = super::get_session(&tx, *target)?;
            if target.parent_id != Some(owner.id) && owner.parent_id != Some(target.id) {
                return Err(AppError::Forbidden.into());
            }
            if guard.is_stopping(&target) {
                return Err(AppError::Busy.into());
            }
            if *mode == DeliveryMode::Followup {
                if owner.parent_id.is_some() || target.parent_id != Some(owner.id) {
                    return Err(AppError::Forbidden.into());
                }
                authorize_host_work(&tx, owner.id)?;
                let workspace = super::workspaces::project_in(&tx, target.id)?;
                authorize_workspace(&tx, owner.root_id, workspace)?;
                authorize_request(&tx, owner.id, task.request_id)?;
            } else if task.request_id.is_some() {
                return Err(AppError::Conflict.into());
            }
            let id = ItemId::from(operation.identity("input"));
            let item = super::transactions::submit_in(
                &tx,
                &super::transactions::SubmissionRequest {
                    branch_id: target.selected_branch_id,
                    item_id: id,
                    turn_id: TurnId::new(),
                    input: task.input.clone(),
                    source: MessageSource::Agent {
                        source: Reference::Item {
                            target: operation.source.clone(),
                        },
                    },
                    mode: (*mode).into(),
                    reply_to: None,
                    created_at: super::now(),
                },
            )?;
            if let Some(request) = task.request_id {
                super::bots::associate_task_in(&tx, item.id, request)?;
            }
            let receipt = crate::AgentReceipt {
                agent_id: target.id,
                input_item_id: id,
            };
            record(&tx, &operation, &OperationReceipt::Input(receipt.clone()))?;
            tx.commit().map_err(db)?;
            store.notify_input(receipt.agent_id, true);
            Ok(receipt)
        })
        .await
    }
    /// Preflight may touch the filesystem, but the writer alone authorizes creation.
    pub(crate) async fn tool_workspace_preflight(
        &self,
        context: ToolContext,
        workspace: ProjectId,
        spec: serde_json::Value,
    ) -> Result<Option<PathBuf>> {
        let source = invocation_ref(&context);
        self.read_tool_snapshot(context, move |c, owner, _| {
            if owner.parent_id.is_some() {
                return Err(AppError::Forbidden.into());
            }
            if super::requests::tool_creation(c, &source, &spec)?.is_some() {
                return Ok(None);
            }
            Ok(Some(tool_workspace(c, &owner, workspace)?.directory))
        })
        .await
    }

    pub(crate) async fn create_tool_child(
        &self,
        context: ToolContext,
        child: ToolChild,
        catalog: SharedCatalog,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Result<AgentReceipt> {
        let store = self.clone();
        self.call(move |c| {
            let ToolChild {
                request,
                workspace,
                spec,
                preflight,
            } = child;
            let _permit = permit;
            let flags = store.control.read();
            let tx = c.transaction().map_err(db)?;
            let owner = super::tool_owner(&tx, &flags, &context)?;
            if owner.parent_id.is_some() {
                return Err(AppError::Forbidden.into());
            }
            let source = invocation_ref(&context);
            if let Some(receipt) = super::requests::tool_creation(&tx, &source, &spec)? {
                return Ok(receipt);
            }
            if request.name.trim().is_empty() {
                return Err(AshError::Config("agent name must not be empty".into()));
            }
            request.input.validate()?;
            authorize_host_work(&tx, owner.id)?;
            let workspace_id = match workspace {
                Some(id) => id,
                None => super::workspaces::project_in(&tx, owner.id)?,
            };
            let project = tool_workspace(&tx, &owner, workspace_id)?;
            if workspace.is_some() && preflight.as_ref() != Some(&project.directory) {
                return Err(AppError::Conflict.into());
            }
            authorize_request(&tx, owner.id, request.request_id)?;
            let identity = uuid::Uuid::from(source.tool_item_id);
            let receipt = AgentReceipt {
                agent_id: SessionId::from(identity),
                input_item_id: ItemId::from(uuid::Uuid::new_v5(&identity, b"ash.agent_initial")),
            };
            let value = child_session(&tx, &owner, receipt.agent_id, &request, &catalog)?;
            super::requests::create_in(
                &tx,
                value,
                super::requests::AgentCreation {
                    source: Reference::Invocation { target: source },
                    spec,
                    initial: (receipt.input_item_id, request.input),
                    request: request.request_id,
                    operation: None,
                    workspace,
                },
            )?;
            tx.commit().map_err(db)?;
            store.input_changes.notify_session(owner.id);
            store.notify_input(receipt.agent_id, true);
            Ok(receipt)
        })
        .await
    }

    pub(crate) async fn deliver_tool_input(
        &self,
        context: ToolContext,
        target: SessionId,
        task: AgentTask,
        mode: DeliveryMode,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Result<AgentReceipt> {
        task.input.validate()?;
        let store = self.clone();
        self.call(move |c| {
            let _permit = permit;
            let flags = store.control.read();
            let tx = c.transaction().map_err(db)?;
            let owner = super::tool_owner(&tx, &flags, &context)?;
            let target = super::get_session(&tx, target)?;
            if target.parent_id != Some(owner.id) && owner.parent_id != Some(target.id) {
                return Err(AppError::Forbidden.into());
            }
            if flags.is_stopping(&target) {
                return Err(AppError::Busy.into());
            }
            if mode == DeliveryMode::Followup {
                if owner.parent_id.is_some() || target.parent_id != Some(owner.id) {
                    return Err(AppError::Forbidden.into());
                }
                authorize_host_work(&tx, owner.id)?;
                authorize_workspace(
                    &tx,
                    owner.root_id,
                    super::workspaces::project_in(&tx, target.id)?,
                )?;
                authorize_request(&tx, owner.id, task.request_id)?;
            } else if task.request_id.is_some() {
                return Err(AppError::Conflict.into());
            }
            let source = invocation_ref(&context);
            let id = ItemId::from(uuid::Uuid::new_v5(
                &uuid::Uuid::from(source.tool_item_id),
                b"ash.agent_input",
            ));
            let fresh = !tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM items WHERE id=?1)",
                    [id.to_string()],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(db)?;
            super::transactions::submit_in(
                &tx,
                &super::transactions::SubmissionRequest {
                    branch_id: target.selected_branch_id,
                    item_id: id,
                    turn_id: TurnId::new(),
                    input: task.input,
                    source: MessageSource::Agent {
                        source: Reference::Invocation { target: source },
                    },
                    mode: mode.into(),
                    reply_to: None,
                    created_at: super::now(),
                },
            )?;
            if let Some(request) = task.request_id {
                super::bots::associate_task_in(&tx, id, request)?;
            }
            tx.commit().map_err(db)?;
            if fresh {
                store.notify_input(target.id, true);
            }
            Ok(AgentReceipt {
                agent_id: target.id,
                input_item_id: id,
            })
        })
        .await
    }

    pub(crate) async fn interrupt_tool_child(
        &self,
        context: ToolContext,
        target: SessionId,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Result<CancellationToken> {
        let store = self.clone();
        self.call(move |c| {
            let _permit = permit;
            let mut flags = store.control.write();
            let tx = c.transaction().map_err(db)?;
            let owner = super::tool_owner(&tx, &flags, &context)?;
            let invocation = invocation_ref(&context).tool_item_id;
            // Tool replays are valid only during the originating execution.
            let interrupts = store.execution_signals(context.turn_id).tool_interrupts;
            if let Some((previous, settled)) = interrupts.lock().get(&invocation) {
                if *previous != target {
                    return Err(AppError::Conflict.into());
                }
                return Ok(settled.clone());
            }
            let child = super::get_session(&tx, target)?;
            if owner.parent_id.is_some() || child.parent_id != Some(owner.id) {
                return Err(AppError::Forbidden.into());
            }
            if flags.is_stopping(&child) {
                return Err(AppError::Busy.into());
            }
            let branch = super::transactions::get_branch(&tx, child.selected_branch_id)?;
            super::dispatch::pause_scope(&tx, &child)?;
            tx.commit().map_err(db)?;
            store
                .goal_drivers
                .lock()
                .disarm(owner.id, crate::GoalDisarmReason::Stop);
            if let Some(TurnHead::Running { turn_id }) = branch.head {
                store.execution_cancellation(turn_id).cancel();
            }
            let settled = store.track_committed_stop(&mut flags, target, [target]);
            interrupts
                .lock()
                .insert(invocation, (target, settled.clone()));
            Ok(settled)
        })
        .await
    }

    #[cfg(test)]
    pub async fn deliver_operation(
        &self,
        branch: ash_core::BranchId,
        id: ItemId,
        task: crate::AgentTask,
        source: Reference,
        mode: ash_core::InputMode,
    ) -> Result<(std::sync::Arc<ash_core::Item>, bool)> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let fresh = !tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM items WHERE id=?1)",
                    [id.to_string()],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(db)?;
            let input = super::transactions::submit_in(
                &tx,
                &super::transactions::SubmissionRequest {
                    branch_id: branch,
                    item_id: id,
                    turn_id: TurnId::new(),
                    input: task.input,
                    source: MessageSource::Agent { source },
                    mode,
                    reply_to: None,
                    created_at: super::now(),
                },
            )?;
            if let Some(request) = task.request_id {
                super::bots::associate_task_in(&tx, input.id, request)?;
            }
            tx.commit().map_err(db)?;
            Ok((std::sync::Arc::new(input), fresh))
        })
        .await
    }
}

#[cfg(test)]
#[path = "target_domain_tests.rs"]
mod target_tests;
