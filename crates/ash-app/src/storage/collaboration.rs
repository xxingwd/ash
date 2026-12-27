//! Trusted creation and admission of a direct child in the same control tree.
use super::{
    bots, commit_staged, configured_root, db, decode, dispatch, encode, get_project, get_session,
    id, session, session_access, workspaces, Result, Store,
};
use crate::{session_publication::BranchScope, Session};
use ash_core::{AppError, AshError, Input, ItemId, ProjectId, SessionId, Usage};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::OwnedSemaphorePermit;

pub(super) const MAX_CHILDREN: u32 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChildSource {
    pub scope: BranchScope,
    pub item: ItemId,
}

#[derive(Clone, Debug)]
pub struct ChildRequest {
    pub source: ChildSource,
    pub child: SessionId,
    pub input_item: ItemId,
    pub name: String,
    pub input: Input,
    pub workspace: Option<ProjectId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChildReceipt {
    pub scope: BranchScope,
    pub input_item: ItemId,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Spec {
    name: String,
    workspace: Option<ProjectId>,
}

pub(super) fn workspace_permitted(
    c: &Connection,
    parent: &Session,
    workspace: ProjectId,
) -> Result<bool> {
    if get_project(c, workspace)?.archived {
        return Ok(false);
    }
    if bots::bot_enabled(c, parent.id)?.is_some() {
        bots::workspace_allowed(c, parent.id, workspace)
    } else {
        Ok(workspaces::project_in(c, parent.id)? == workspace)
    }
}

pub(super) fn child_model(c: &Connection, root: SessionId) -> Result<Option<ash_core::ModelId>> {
    c.query_row(
        "SELECT model FROM session_child_models WHERE session_id=?1",
        [root.to_string()],
        |row| row.get::<_, String>(0).map(ash_core::ModelId::new),
    )
    .optional()
    .map_err(db)
}

pub(super) fn allows_managed_root(
    c: &Connection,
    root: &Session,
    route: &str,
    dispatch: bool,
) -> Result<bool> {
    Ok(session_access::allowed(c, root)?
        || session_access::allows_web_bot(c, root, route, dispatch)?)
}

pub(super) fn managed_root(c: &Connection, root: SessionId) -> Result<bool> {
    c.query_row(
        &format!(
            "SELECT {} FROM (SELECT ?1 AS id) r",
            session_access::MANAGED
        ),
        [root.to_string()],
        |r| r.get(0),
    )
    .map_err(db)
}

pub(super) fn member_config(session: &Session) -> bool {
    session.parent_id.is_none()
        || session.config == ash_agent::AgentConfig::new(session.config.model.clone(), None, None)
}

pub(super) fn attached_member(c: &Connection, session: &Session) -> Result<bool> {
    if session.archived
        || !member_config(session)
        || session.parent_id != Some(session.root_id)
        || session.id == session.root_id
    {
        return Ok(false);
    }
    c.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM bots WHERE session_id=?1)
         AND EXISTS(SELECT 1 FROM flat_agent_creations WHERE child_id=?1 AND parent_id=?2)",
        params![session.id.to_string(), session.root_id.to_string()],
        |row| row.get(0),
    )
    .map_err(db)
}

/// The root's read authorization is distinct from a child's ability to dispatch:
/// pausing a root does not erase the child from its historical member set.
pub(super) fn visible_member(c: &Connection, session: &Session, route: &str) -> Result<bool> {
    if !attached_member(c, session)? {
        return Ok(false);
    }
    let parent = get_session(c, session.root_id)?;
    Ok(parent.project_id == session.project_id && allows_managed_root(c, &parent, route, false)?)
}

pub(super) fn live_child(c: &Connection, parent: &Session, child: &Session) -> Result<bool> {
    Ok(parent.id == child.root_id
        && parent.project_id == child.project_id
        && attached_member(c, child)?)
}

pub(super) fn eligible_child(
    c: &Connection,
    parent: &Session,
    child: &Session,
    route: &str,
) -> Result<bool> {
    Ok(live_child(c, parent, child)?
        && allows_managed_root(c, parent, route, false)?
        && bots::bot_enabled(c, parent.id)? != Some(false)
        && workspace_permitted(c, parent, workspaces::project_in(c, child.id)?)?)
}

pub(super) fn eligible_member(c: &Connection, session: &Session, route: &str) -> Result<bool> {
    let parent = get_session(c, session.root_id)?;
    Ok(!dispatch::state(c, parent.id)?.is_paused() && eligible_child(c, &parent, session, route)?)
}

fn insert_child(
    tx: &Transaction<'_>,
    parent: &Session,
    request: &ChildRequest,
    workspace: ProjectId,
    model: ash_core::ModelId,
) -> Result<Session> {
    let mut session = configured_root(
        request.child,
        parent.project_id,
        ash_agent::AgentConfig::new(model, None, None),
    );
    session.root_id = parent.id;
    session.parent_id = Some(parent.id);
    session.name = request.name.clone();
    tx.execute("INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,config,created_at,updated_at,usage)
        VALUES(?1,?2,?3,?3,?4,?5,?6,?7,?7,?8)", params![session.id.to_string(), session.project_id.to_string(), parent.id.to_string(),
        session.selected_branch_id.to_string(), session.name, encode(&session.config)?, session.created_at, encode(&Usage::default())?]).map_err(db)?;
    tx.execute(
        "INSERT INTO branches(id,session_id) VALUES(?1,?2)",
        params![
            session.selected_branch_id.to_string(),
            session.id.to_string()
        ],
    )
    .map_err(db)?;
    workspaces::bind_in(tx, session.id, workspace)?;
    workspaces::inherit(tx, parent.id, session.id)?;
    Ok(session)
}

fn replay_creation(
    c: &Connection,
    request: &ChildRequest,
    spec: &Spec,
) -> Result<Option<ChildReceipt>> {
    let row = c
        .query_row(
            "SELECT parent_id,source_branch_id,source_item_id,child_branch_id,input_item_id,spec
        FROM flat_agent_creations WHERE child_id=?1",
            [request.child.to_string()],
            |r| {
                Ok((
                    ChildSource {
                        scope: BranchScope {
                            session_id: id(r, "parent_id")?,
                            branch_id: id(r, "source_branch_id")?,
                        },
                        item: id(r, "source_item_id")?,
                    },
                    ChildReceipt {
                        scope: BranchScope {
                            session_id: request.child,
                            branch_id: id(r, "child_branch_id")?,
                        },
                        input_item: id(r, "input_item_id")?,
                    },
                    decode::<Spec>(r.get("spec")?)?,
                ))
            },
        )
        .optional()
        .map_err(db)?;
    let Some((source, receipt, saved_spec)) = row else {
        return Ok(None);
    };
    if request.source != source
        || request.input_item != receipt.input_item
        || *spec != saved_spec
        || !session::replay_agent(
            c,
            receipt.scope,
            receipt.input_item,
            &request.input,
            source.scope,
            source.item,
            ash_core::InputMode::Followup,
        )?
    {
        return Err(AppError::Conflict.into());
    }
    Ok(Some(receipt))
}

impl Store {
    pub(crate) async fn finish_execution(
        &self,
        scope: BranchScope,
        execution: crate::session_publication::ExecutionId,
        outcome: session::ExecutionOutcome,
        usage: Usage,
        provider_bound: bool,
        requested_stop: ash_core::CancellationToken,
    ) -> Result<session::ExecutionOutcome> {
        let control = self.control.clone();
        let wake = self.input_changes.clone();
        self.writer_call(move |c, registry| {
            let flags = control.read();
            let source = get_session(c, scope.session_id)?;
            let outcome = if requested_stop.is_cancelled() || flags.is_stopping(&source) {
                session::ExecutionOutcome::Cancelled
            } else { outcome };
            let owners = registry.sessions()?;
            if let Some(parent) = source.parent_id {
                let managed: bool = c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM flat_agent_creations WHERE child_id=?1 AND parent_id=?2)",
                    params![source.id.to_string(), parent.to_string()], |row| row.get(0),
                ).map_err(db)?;
                if managed && parent == source.root_id && parent != source.id {
                    owners.load_id(c,parent)?;
                    let [Some(owner), Some(parent_owner)] = owners.active.get_disjoint_mut([&source.id, &parent]) else {
                        return Err(AppError::StorageUnavailable.into());
                    };
                    owner.check_scope(scope)?;
                    let stopping = flags.is_stopping_scope(parent, parent);
                    if owner.finish_reported(c, execution, outcome, usage, provider_bound, Some((parent_owner,session::ReportKind::Child { stopping })))? {
                        wake.ready.notify_one();
                    }
                    return Ok(outcome);
                }
            }
            if let Some((dest,input)) = super::project_agents::report_target(c,source.id,&owners.project_reports)? {
                let bot=dest.session_id;
                if !flags.is_stopping_scope(bot,bot) && !flags.shutdown {
                    owners.load(c,dest)?;
                    let [Some(owner),Some(recipient)] = owners.active.get_disjoint_mut([&source.id,&bot]) else {
                        return Err(AppError::StorageUnavailable.into());
                    };
                    owner.check_scope(scope)?;
                    let kind=session::ReportKind::Project {input};
                    if owner.finish_reported(c,execution,outcome,usage,provider_bound,Some((recipient,kind)))? {
                        wake.ready.notify_one();
                    }
                    return Ok(outcome);
                }
            }
            let owner = owners.active.get_mut(&source.id).ok_or(AppError::NotFound)?;
            owner.check_scope(scope)?;
            owner.finish_reported(c, execution, outcome, usage, provider_bound, None)?;
            Ok(outcome)
        }).await
    }
}

impl Store {
    /// Writer admission reserved for the trusted host. Neither a visible member
    /// nor a client-chosen item ID grants authority to invoke this operation.
    pub(crate) async fn create_child(
        &self,
        request: ChildRequest,
        route: Arc<str>,
        models: Option<crate::models::SharedCatalog>,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Result<ChildReceipt> {
        let control = self.control.clone();
        let wake = self.input_changes.clone();
        self.writer_call(move |c, owners| {
            let _permit = permit;
            let flags = control.read();
            if flags.shutdown { return Err(AppError::StorageUnavailable.into()); }
            let parent_id = request.source.scope.session_id;
            let (owners, catalog) = owners.sessions_and_catalog()?;

            if request.name.trim().is_empty() || request.name.len() > 200 || request.child == parent_id {
                return Err(AppError::Conflict.into());
            }
            let spec = Spec { name: request.name.clone(), workspace: request.workspace };
            let tx = c.transaction().map_err(db)?;
            let staged = (|| {
                let parent = get_session(&tx, parent_id)?;
                owners.load(&tx,session_access::scope(&parent))?;
                let parent_owner=&owners.active[&parent_id];
                parent_owner.publication.check_valid()?;
                if let Some(receipt) = replay_creation(&tx, &request, &spec)? {
                    owners.load(&tx,receipt.scope)?.publication.check_valid()?;
                    return Ok((receipt, None));
                }
                if tx.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1)", [request.child.to_string()],|r|r.get::<_,bool>(0)).map_err(db)? { return Err(AppError::Conflict.into()); }
                super::ensure_session_id_available(&tx, request.child)?;
                parent_owner.check_scope(request.source.scope)?;
                if !allows_managed_root(&tx, &parent, &route, true)? {
                    return Err(AppError::Forbidden.into());
                }
                if flags.is_stopping(&parent) || flags.is_stopping_scope(request.child, parent_id)
                    || dispatch::state(&tx, parent_id)?.is_paused() {
                    return Err(AppError::Busy.into());
                }
                session::require_consumed_source(&tx, request.source.scope, request.source.item)?;
                let count: u32 = tx.query_row("SELECT count(*) FROM sessions WHERE root_id=?1 AND id<>?1", [parent_id.to_string()], |r| r.get(0)).map_err(db)?;
                if count >= MAX_CHILDREN { return Err(AppError::Overloaded.into()); }
                let workspace = request.workspace.unwrap_or(workspaces::project_in(&tx, parent_id)?);
                if !workspace_permitted(&tx, &parent, workspace)? { return Err(AppError::Forbidden.into()); }
                let model = if let Some(model) = child_model(&tx, parent.id)? {
                    model
                } else if let Some(models) = &models {
                    let preferred: Option<String> = tx.query_row(
                        "SELECT value FROM preferences WHERE key='child_model'", [], |row| row.get(0)
                    ).optional().map_err(db)?;
                    let catalog = models.read();
                    let model = preferred.as_deref()
                        .filter(|model| catalog.models.context_window(model).is_ok())
                        .unwrap_or(&catalog.selected);
                    ash_core::ModelId::new(model)
                } else {
                    parent.config.model.clone()
                };
                let session = insert_child(&tx, &parent, &request, workspace, model)?;
                let scope = session_access::scope(&session);
                session::enqueue_agent(&tx, scope, request.input_item, &request.input, request.source.scope, request.source.item)?;
                tx.execute("INSERT INTO flat_agent_creations(child_id,parent_id,source_branch_id,source_item_id,child_branch_id,input_item_id,spec)
                    VALUES(?1,?2,?3,?4,?5,?6,?7)", params![request.child.to_string(), parent_id.to_string(), request.source.scope.branch_id.to_string(),
                    request.source.item.to_string(), scope.branch_id.to_string(), request.input_item.to_string(), encode(&spec)?]).map_err(db)?;
                let child = session::SessionOwner::boot_in(&tx, scope, true)?;
                let parent_plan = parent_owner.stage_catalog_metadata(&tx, false)?;
                let child_row = session::summary::current(&tx, None, session, false)?;
                Ok((ChildReceipt { scope, input_item: request.input_item }, Some((child, child_row, parent_plan))))
            })();
            let (receipt, staged) = commit_staged(tx, staged).inspect_err(|error| {
                if matches!(error, AshError::App(AppError::OutcomeUnknown)) {
                    if let Some(owner) = owners.active.get_mut(&parent_id) { owner.publication.invalidate(); }
                    catalog.invalidate();
                }
            })?;
            if let Some((child, child_row, publication)) = staged {
                owners.member_roots.insert(parent_id);
                catalog.created(&child_row.session);
                owners.changes.insert(request.child, child_row);
                owners.active.insert(request.child, child);
                owners.active.get_mut(&parent_id).ok_or(AppError::StorageUnavailable)?.publication.publish(publication);
                wake.ready.notify_one();
            }
            Ok(receipt)
        }).await
    }
}

#[cfg(test)]
#[path = "collaboration_tests.rs"]
mod tests;
