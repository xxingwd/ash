//! Audit v47 collaboration acceptance without projecting executable receipts.
use super::flat_session_plan::{Placement, Plan};
use crate::operations::{
    AgentReceipt, CreateAgent, DeliveryMode, HostAction, HostOperation, OperationReceipt,
};
use ash_core::{
    BranchId, Content, Input, InputMode, InvocationRef, ItemBody, ItemId, ItemRef, MessageContent,
    MessageSource, ProjectId, Reference, SessionId,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error(
        "host operation {id} for {owner} disagrees with its original request, receipt or history"
    )]
    Operation { owner: SessionId, id: Uuid },
    #[error("cannot preserve original invocation source for Agent input {0}")]
    Invocation(ItemId),
    #[error("cannot preserve original creation of Agent {0}")]
    Creation(SessionId),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
}
type Result<T> = std::result::Result<T, Error>;

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Creation {
    Host { operation_id: Uuid, source: ItemRef },
    Tool { invocation: InvocationRef },
}

#[derive(serde::Serialize, Default, Debug)]
pub(super) struct Report {
    pub operations: usize,
    pub creations: usize,
}

pub(super) fn stage(source: &Connection, target: &Transaction<'_>, plan: &Plan) -> Result<Report> {
    audit_invocation_inputs(source, target, plan)?;
    let mut report = Report::default();
    let mut operations = source.prepare("SELECT owner_session,operation_id,request,receipt FROM host_operations ORDER BY owner_session,operation_id")?;
    let mut rows = operations.query([])?;
    while let Some(row) = rows.next()? {
        let owner: SessionId = id(row.get(0)?)?;
        let key: Uuid = id(row.get(1)?)?;
        let raw: String = row.get(2)?;
        let receipt: String = row.get(3)?;
        let invalid = || Error::Operation { owner, id: key };
        let operation: HostOperation = exact_json(&raw).ok_or_else(invalid)?;
        let result: OperationReceipt = exact_json(&receipt).ok_or_else(invalid)?;
        if plan.excluded_channel_sessions.contains(&owner) {
            let receiver = match result {
                OperationReceipt::Input(ref receipt) => receipt.agent_id,
                OperationReceipt::Interrupted { target, .. } => target,
            };
            let action_receiver = match &operation.action {
                HostAction::Deliver { target, .. } | HostAction::Interrupt { target } => *target,
                HostAction::Create(_) | HostAction::CreateInWorkspace { .. } => receiver,
            };
            if [operation.source.session_id, receiver, action_receiver]
                .iter()
                .any(|id| plan.selected.contains_key(id))
            {
                return Err(invalid());
            }
            continue;
        }
        if operation.id.0 != key || operation.source.session_id != owner || operation.source.content_index.is_some()
            || !target.prepare_cached("SELECT 1 FROM items WHERE id=?1 AND session_id=?2 AND kind='message' AND visibility='public' AND json_type(body,'$.submission')='object' AND json_extract(body,'$.source')!='assistant'")?
                .exists(params![operation.source.item_id.to_string(),owner.to_string()])? {
            return Err(invalid());
        }
        if verify(source, target, plan, &operation, result)? {
            report.creations += 1;
        }
        target.execute(
            "INSERT INTO imported_host_operations VALUES(?1,?2,?3,?4)",
            params![owner.to_string(), key.to_string(), raw, receipt],
        )?;
        report.operations += 1;
    }
    let mut creation = source
        .prepare("SELECT session_id,source_session,input_id,source,request FROM agent_creations")?;
    let mut rows = creation.query([])?;
    while let Some(row) = rows.next()? {
        let child: SessionId = id(row.get(0)?)?;
        let parent: SessionId = id(row.get(1)?)?;
        let invalid = || Error::Creation(child);
        if plan.excluded_channel_sessions.contains(&child) {
            if !plan.excluded_channel_sessions.contains(&parent) {
                return Err(invalid());
            }
            continue;
        }
        let raw_source: String = row.get(3)?;
        let creation: Creation = exact_json(&raw_source).ok_or_else(invalid)?;
        match creation {
            Creation::Host { .. }
                if target
                    .prepare_cached("SELECT 1 FROM imported_agent_creations WHERE child_id=?1")?
                    .exists([child.to_string()])? => {}
            Creation::Host { .. } => return Err(invalid()),
            Creation::Tool { invocation } => {
                let receipt = AgentReceipt {
                    agent_id: child,
                    input_item_id: id(row.get(2)?)?,
                };
                let request: String = row.get(4)?;
                let branch =
                    tool_creation_branch(source, plan, parent, &receipt, &invocation, &request)?;
                archive_creation(target, parent, &receipt, branch, &raw_source, &request)?;
                report.creations += 1;
            }
        }
    }
    Ok(report)
}

/// Invocation provenance is independent of tool output: the execution must
/// survive, and any existing tool Item must be exactly the one named by it.
fn invocation_exists(source: &Connection, plan: &Plan, invocation: &InvocationRef) -> Result<bool> {
    if !(plan.ends.contains_key(&invocation.turn_id)
        || plan.interrupted.contains_key(&invocation.turn_id))
    {
        return Ok(false);
    }
    if !source
        .prepare_cached(
            "SELECT 1 FROM turns WHERE id=?1 AND session_id=?2 AND execution_kind='conversation'",
        )?
        .exists(params![
            invocation.turn_id.to_string(),
            invocation.session_id.to_string()
        ])?
    {
        return Ok(false);
    }
    if let Some(tool) = plan.items.get(&invocation.tool_item_id) {
        return Ok(
            matches!(tool.placement, Placement::Positioned {turn,..} if turn==invocation.turn_id)
                && matches!(tool.body, ItemBody::Tool { .. })
                && plan.branches[&tool.owner].session == invocation.session_id,
        );
    }
    // A missing Item is legal, but an Item outside the retained plan is not.
    Ok(!source
        .prepare_cached("SELECT 1 FROM items WHERE id=?1")?
        .exists([invocation.tool_item_id.to_string()])?)
}

fn audit_invocation_inputs(
    source: &Connection,
    candidate: &Transaction<'_>,
    plan: &Plan,
) -> Result<()> {
    for (&id, item) in &plan.items {
        let ItemBody::Message {
            source:
                MessageSource::Agent {
                    source: Reference::Invocation { target: invocation },
                },
            submission: Some(submission),
            reply_to,
            ..
        } = &item.body
        else {
            continue;
        };
        let receiver = plan.branches[&item.owner].session;
        if reply_to.is_some() {
            return Err(Error::Invocation(id));
        }
        if invocation_exists(source, plan, invocation)? {
            if !check_target(
                source,
                plan,
                invocation.session_id,
                receiver,
                submission.original_mode == InputMode::Inject,
            )? || channel_task(source, id)?
            {
                return Err(Error::Invocation(id));
            }
        } else {
            audit_deleted_invocation(
                source, candidate, plan, id, invocation, receiver, submission,
            )?;
        }
    }
    Ok(())
}

fn audit_deleted_invocation(
    source: &Connection,
    candidate: &Transaction<'_>,
    plan: &Plan,
    input: ItemId,
    invocation: &InvocationRef,
    receiver: SessionId,
    submission: &ash_core::Submission,
) -> Result<()> {
    let invalid = || Error::Invocation(input);
    if plan
        .excluded_channel_sessions
        .contains(&invocation.session_id)
        || submission.original_mode != InputMode::Inject
        || !plan.selected.contains_key(&receiver)
    {
        return Err(invalid());
    }
    // V27 only preserves this shape when the sender Session, execution Message
    // and tool Part were all absent. It cannot prove older caller-supplied input
    // identities, so require v47's deterministic delivery identity as well.
    let expected = ItemId::from(Uuid::new_v5(
        &Uuid::from(invocation.tool_item_id),
        b"ash.agent_input",
    ));
    let (absent, root): (bool, bool) = source.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM sessions WHERE id=?1)
             AND NOT EXISTS(SELECT 1 FROM turns WHERE id=?2)
             AND NOT EXISTS(SELECT 1 FROM items WHERE id=?3),
             EXISTS(SELECT 1 FROM sessions WHERE id=?4 AND parent_id IS NULL AND root_id=id)",
        params![
            invocation.session_id.to_string(),
            invocation.turn_id.to_string(),
            invocation.tool_item_id.to_string(),
            receiver.to_string()
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if input != expected || !absent || !root || channel_task(source, input)? {
        return Err(invalid());
    }
    reserve_removed_session(candidate, invocation.session_id)
}

fn channel_task(source: &Connection, input: ItemId) -> Result<bool> {
    Ok(source
        .prepare_cached("SELECT 1 FROM bot_tasks WHERE task_input_id=?1")?
        .exists([input.to_string()])?)
}

fn tool_creation_branch(
    source: &Connection,
    plan: &Plan,
    parent: SessionId,
    receipt: &AgentReceipt,
    invocation: &InvocationRef,
    request: &str,
) -> Result<BranchId> {
    let child = receipt.agent_id;
    let input = receipt.input_item_id;
    let invalid = || Error::Creation(child);
    let item = plan.items.get(&input).ok_or_else(invalid)?;
    let ItemBody::Message {
        source: MessageSource::Agent { source: origin },
        submission: Some(submission),
        reply_to: None,
        ..
    } = &item.body
    else {
        return Err(invalid());
    };
    // Older tool creations can point straight to their persisted tool Item.
    let exact = match origin {
        Reference::Invocation { target } => target == invocation,
        Reference::Item { target } => {
            target.session_id == parent
                && target.item_id == invocation.tool_item_id
                && target.content_index.is_none()
                && plan.items.contains_key(&target.item_id)
        }
        _ => false,
    };
    if !exact
        || invocation.session_id != parent
        || plan.branches[&item.owner].session != child
        || !matches!(
            submission.original_mode,
            InputMode::Followup | InputMode::Steer
        )
        || !check_target(source, plan, parent, child, false)?
        || !invocation_exists(source, plan, invocation)?
        || channel_task(source, input)?
    {
        return Err(invalid());
    }
    // Preserve the original recipe as bytes. Only interpret the fields whose
    // references would otherwise be dropped or rebound at cutover.
    let spec: serde_json::Value = serde_json::from_str(request).map_err(|_| invalid())?;
    if !spec.is_object() || spec.get("request_id").is_some_and(|value| !value.is_null()) {
        return Err(invalid());
    }
    let workspace = spec
        .get("workspace")
        .filter(|value| !value.is_null())
        .map(|value| serde_json::from_value::<ProjectId>(value.clone()))
        .transpose()
        .map_err(|_| invalid())?;
    if !source.prepare_cached("SELECT 1 FROM sessions c JOIN sessions p ON p.id=?2 AND p.project_id=c.project_id
        JOIN session_workspaces w ON w.session_id=c.id WHERE c.id=?1 AND (?3 IS NULL OR w.project_id=?3)")?
        .exists(params![child.to_string(),parent.to_string(),workspace.map(|id|id.to_string())])? {
        return Err(invalid());
    }
    Ok(item.owner)
}

fn verify(
    source: &Connection,
    target: &Transaction<'_>,
    plan: &Plan,
    op: &HostOperation,
    receipt: OperationReceipt,
) -> Result<bool> {
    let owner = op.source.session_id;
    let invalid = || Error::Operation { owner, id: op.id.0 };
    let identity = |kind| Uuid::new_v5(&op.id.0, format!("ash.host.{kind}/{owner}").as_bytes());
    match (&op.action, receipt) {
        (
            HostAction::Create(request) | HostAction::CreateInWorkspace { request, .. },
            OperationReceipt::Input(AgentReceipt {
                agent_id,
                input_item_id,
            }),
        ) => {
            if agent_id != identity("child").into()
                || input_item_id != identity("input").into()
                || request.request_id.is_some()
                || request.name.trim().is_empty()
                || request.input.validate().is_err()
            {
                return Err(invalid());
            }
            let workspace = match &op.action {
                HostAction::CreateInWorkspace { workspace, .. } => Some(*workspace),
                _ => None,
            };
            if !check_target(source, plan, owner, agent_id, false)? {
                require_missing_item(source, input_item_id, invalid)?;
                reserve_removed_session(target, agent_id)?;
                return Ok(false);
            }
            let branch = audit_input(
                target,
                plan,
                op,
                agent_id,
                input_item_id,
                &request.input,
                InputMode::Followup,
            )?;
            stage_creation(
                source,
                target,
                op,
                agent_id,
                input_item_id,
                branch,
                request,
                workspace,
            )?;
            Ok(true)
        }
        (
            HostAction::Deliver {
                target: receiver,
                task,
                mode,
            },
            OperationReceipt::Input(AgentReceipt {
                agent_id,
                input_item_id,
            }),
        ) => {
            if *receiver != agent_id
                || input_item_id != identity("input").into()
                || task.input.validate().is_err()
                || task.request_id.is_some()
            {
                return Err(invalid());
            }
            if check_target(
                source,
                plan,
                owner,
                *receiver,
                matches!(mode, DeliveryMode::Inject),
            )? {
                let mode = match mode {
                    DeliveryMode::Followup => InputMode::Followup,
                    DeliveryMode::Inject => InputMode::Inject,
                };
                audit_input(target, plan, op, agent_id, input_item_id, &task.input, mode)?;
            } else {
                require_missing_item(source, input_item_id, invalid)?;
                reserve_removed_session(target, agent_id)?;
            }
            Ok(false)
        }
        (
            HostAction::Interrupt { target: receiver },
            OperationReceipt::Interrupted {
                target: recorded,
                execution,
            },
        ) if *receiver == recorded => {
            let live = check_target(source, plan, owner, *receiver, false)?;
            if let Some(execution) = execution {
                let recorded: Option<(String, String)> = source
                    .query_row(
                        "SELECT session_id,state_kind FROM turns WHERE id=?1",
                        [execution.turn_id.to_string()],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let valid = match recorded {
                    Some((owner, state)) => {
                        live && owner == receiver.to_string()
                            && matches!(state.as_str(), "running" | "finished")
                    }
                    None => !live,
                };
                if execution.session_id != *receiver || !valid {
                    return Err(invalid());
                }
            }
            if !live {
                reserve_removed_session(target, *receiver)?;
            }
            Ok(false)
        }
        _ => Err(invalid()),
    }
}

fn id<T: std::str::FromStr>(value: String) -> rusqlite::Result<T> {
    value.parse().map_err(|_| rusqlite::Error::InvalidQuery)
}

// Deleting the target in v47 did not delete another session's host receipt.
// Absence can be retained as an audit identity, but never reconstructed.
fn check_target(
    source: &Connection,
    plan: &Plan,
    owner: SessionId,
    receiver: SessionId,
    both_directions: bool,
) -> Result<bool> {
    let related: Option<bool> = source.query_row(
        "SELECT COALESCE(r.root_id=o.root_id AND ((r.parent_id=o.id AND (o.parent_id IS NULL OR ?3)) OR (?3 AND o.parent_id=r.id)),0)
         FROM sessions r JOIN sessions o ON o.id=?1 WHERE r.id=?2",
        params![owner.to_string(),receiver.to_string(),both_directions],|row|row.get(0)).optional()?;
    match related {
        None if receiver != owner => Ok(false),
        Some(true) if plan.selected.contains_key(&receiver) => Ok(true),
        _ => Err(Error::Creation(receiver)),
    }
}

fn reserve_removed_session(target: &Transaction<'_>, id: SessionId) -> Result<()> {
    target.execute(
        "INSERT INTO session_tombstones(session_id) VALUES(?1) ON CONFLICT DO NOTHING",
        [id.to_string()],
    )?;
    Ok(())
}

fn exact_json<T: DeserializeOwned + Serialize>(raw: &str) -> Option<T> {
    let original: serde_json::Value = serde_json::from_str(raw).ok()?;
    let value: T = serde_json::from_str(raw).ok()?;
    (serde_json::to_value(&value).ok()? == original).then_some(value)
}

fn require_missing_item(
    source: &Connection,
    item: ItemId,
    invalid: impl FnOnce() -> Error,
) -> Result<()> {
    if source
        .prepare_cached("SELECT 1 FROM items WHERE id=?1")?
        .exists([item.to_string()])?
    {
        return Err(invalid());
    }
    Ok(())
}

fn audit_input(
    target: &Transaction<'_>,
    plan: &Plan,
    op: &HostOperation,
    receiver: SessionId,
    id: ItemId,
    input: &Input,
    mode: InputMode,
) -> Result<ash_core::BranchId> {
    let invalid = || Error::Operation {
        owner: op.source.session_id,
        id: op.id.0,
    };
    let original = plan.items.get(&id).ok_or_else(invalid)?;
    let ItemBody::Message {
        source:
            MessageSource::Agent {
                source: Reference::Item { target: origin },
            },
        content,
        submission: Some(submission),
        reply_to: None,
    } = &original.body
    else {
        return Err(invalid());
    };
    if plan.branches[&original.owner].session != receiver || origin != &op.source
        || submission.original_mode != mode || content.len()!=input.content.len()
        || !content.iter().zip(&input.content).all(|(old,requested)|matches!((old,requested),(MessageContent::Text {text},Content::Text(expected)) if text==expected))
        || !target.prepare_cached("SELECT 1 FROM items WHERE id=?1 AND session_id=?2 AND branch_id=?3 AND kind='message' AND visibility='public'")?
            .exists(params![id.to_string(),receiver.to_string(),original.owner.to_string()])? {
        return Err(invalid());
    }
    Ok(original.owner)
}

#[allow(clippy::too_many_arguments)]
fn stage_creation(
    source: &Connection,
    target: &Transaction<'_>,
    op: &HostOperation,
    child: SessionId,
    input: ItemId,
    branch: ash_core::BranchId,
    request: &CreateAgent,
    workspace: Option<ProjectId>,
) -> Result<()> {
    let invalid = || Error::Creation(child);
    let (raw_source, raw_spec): (String, String) = source
        .query_row(
            "SELECT a.source,a.request FROM agent_creations a JOIN sessions c ON c.id=a.session_id
         JOIN sessions p ON p.id=a.source_session AND p.project_id=c.project_id
         JOIN session_workspaces w ON w.session_id=c.id
         WHERE a.session_id=?1 AND a.source_session=?2 AND a.input_id=?3
           AND (?4 IS NULL OR w.project_id=?4)",
            params![
                child.to_string(),
                op.source.session_id.to_string(),
                input.to_string(),
                workspace.map(|p| p.to_string())
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(invalid)?;
    let original: Creation = exact_json(&raw_source).ok_or_else(invalid)?;
    let spec: CreateAgent = exact_json(&raw_spec).ok_or_else(invalid)?;
    if original
        != (Creation::Host {
            operation_id: op.id.0,
            source: op.source.clone(),
        })
        || &spec != request
    {
        return Err(invalid());
    }
    archive_creation(
        target,
        op.source.session_id,
        &AgentReceipt {
            agent_id: child,
            input_item_id: input,
        },
        branch,
        &raw_source,
        &raw_spec,
    )
}

fn archive_creation(
    target: &Transaction<'_>,
    parent: SessionId,
    receipt: &AgentReceipt,
    branch: BranchId,
    source: &str,
    request: &str,
) -> Result<()> {
    let child = receipt.agent_id.to_string();
    target.execute("INSERT INTO imported_agent_creations(child_id,parent_id,input_item_id,child_branch_id,source,request) VALUES(?1,?2,?3,?4,?5,?6)",
        params![child,parent.to_string(),receipt.input_item_id.to_string(),branch.to_string(),source,request])?;
    target.execute(
        "UPDATE sessions SET dispatch_state='paused' WHERE id=?1",
        [child],
    )?;
    Ok(())
}

#[cfg(test)]
#[path = "flat_collaboration_import_tests.rs"]
mod tests;
