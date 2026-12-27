//! Durable ingress and admission policy for ordinary, tool-free text exchanges.

use super::{
    bot_management, collaboration, commit_staged, configured_root, db, encode, get_project,
    get_session, id, query,
    session::{self, enqueue_user, first_start_input, replay_user, session_copy},
    workspaces, Result, Store,
};
use crate::{
    session::SessionOwner,
    session_publication::{BranchScope, CatalogPublication, ExecutionId, SessionSummary},
    Session,
};
use ash_core::{
    AppError, AshError, BranchId, Input, InputMode, ItemId, ProjectId, SessionId, Usage,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::sync::Arc;

pub(crate) struct RootRequest {
    pub id: SessionId,
    pub project: ProjectId,
    pub config: ash_agent::AgentConfig,
    pub child_model: Option<String>,
    pub first: Option<(ItemId, Input)>,
}

fn start_receipt(
    tx: &Transaction<'_>,
    proposed: &Session,
    child_model: Option<&str>,
    item: ItemId,
    input: &Input,
) -> Result<BranchScope> {
    let branch = tx
        .query_row(
            "SELECT branch_id FROM session_starts
             WHERE session_id=?1 AND project_id=?2 AND model=?3 AND input_item_id=?4 AND child_model IS ?5",
            params![
                proposed.id.to_string(),
                proposed.project_id.to_string(),
                proposed.config.model.as_str(),
                item.to_string(),
                child_model
            ],
            |r| id(r, "branch_id"),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::Conflict)?;
    let scope = BranchScope {
        session_id: proposed.id,
        branch_id: branch,
    };
    // The receipt's FK points to the original immutable submission, even if
    // claimed or withdrawn. Reuse the exact send replay comparison (including BLOBs).
    if !replay_user(tx, scope, item, input, InputMode::Followup)? {
        return Err(AppError::Conflict.into());
    }
    Ok(scope)
}

fn session_for_branch(c: &Connection, branch: BranchId) -> Result<Session> {
    c.query_row(
        &format!(
            "SELECT {} FROM sessions s JOIN branches b ON b.session_id=s.id WHERE b.id=?1",
            super::SESSION_FIELDS
        ),
        [branch.to_string()],
        super::session,
    )
    .optional()
    .map_err(db)?
    .ok_or(AppError::NotFound.into())
}

pub(super) fn scope(s: &Session) -> BranchScope {
    BranchScope {
        session_id: s.id,
        branch_id: s.selected_branch_id,
    }
}

// Keep the same aliases for a single root, catalog rows and archive windows.
// A Bot has separate route and dispatch checks. Never admit it as an ordinary root.
pub(super) const ROOT_JOINS: &str = "
    JOIN projects p ON p.id=r.project_id
    LEFT JOIN session_workspaces w ON w.session_id=r.id
    LEFT JOIN bot_workspaces bw ON bw.project_id=p.id
    LEFT JOIN bots bot ON bot.session_id=r.id";

pub(super) const ORDINARY: &str = "bw.project_id IS NULL AND bot.session_id IS NULL";
pub(super) const MANAGED: &str = "NOT EXISTS(
    SELECT 1 FROM sessions child WHERE child.root_id=r.id AND child.id<>r.id AND (
        child.parent_id IS NOT r.id OR
        NOT EXISTS(SELECT 1 FROM flat_agent_creations a WHERE a.child_id=child.id AND a.parent_id=r.id)))";

// Archive and restore also need this check regardless of the archived bit.
pub(super) fn ordinary_root(c: &Connection, session: &Session) -> Result<bool> {
    Ok(root_access(c, session)? == RootAccess::Ordinary)
}

#[derive(PartialEq)]
enum RootAccess {
    Denied,
    Ordinary,
    CheckBot,
}

fn root_access(c: &Connection, session: &Session) -> Result<RootAccess> {
    if session.parent_id.is_some() || session.root_id != session.id {
        return Ok(RootAccess::Denied);
    }
    c.prepare_cached(&format!(
        "SELECT w.project_id, NOT p.archived AND {MANAGED}, {ORDINARY}
         FROM (SELECT ?1 AS id, ?2 AS project_id) r {ROOT_JOINS}"
    ))
    .map_err(db)?
    .query_row(
        params![session.id.to_string(), session.project_id.to_string()],
        |row| {
            if id::<ProjectId>(row, 0)? != session.project_id || !row.get::<_, bool>(1)? {
                Ok(RootAccess::Denied)
            } else if row.get(2)? {
                Ok(RootAccess::Ordinary)
            } else {
                Ok(RootAccess::CheckBot)
            }
        },
    )
    .map_err(db)
}

pub(super) fn allowed(c: &Connection, session: &Session) -> Result<bool> {
    Ok(!session.archived && ordinary_root(c, session)?)
}

pub(super) fn allows_web_bot(
    c: &Connection,
    session: &Session,
    route: &str,
    dispatch: bool,
) -> Result<bool> {
    Ok(!session.archived
        && root_access(c, session)? == RootAccess::CheckBot
        && bot_management::admits(c, session, route, dispatch)?)
}

pub(super) fn allows_input(
    c: &Connection,
    session: &Session,
    route: &str,
    dispatch: bool,
) -> Result<bool> {
    if session.archived {
        return Ok(false);
    }
    match root_access(c, session)? {
        RootAccess::Ordinary => Ok(true),
        RootAccess::CheckBot => bot_management::admits(c, session, route, dispatch),
        RootAccess::Denied => Ok(false),
    }
}

pub(super) fn eligible(c: &Connection, session: &Session, route: &str) -> Result<bool> {
    if session.parent_id.is_some() {
        return collaboration::eligible_member(c, session, route);
    }
    allows_input(c, session, route, true)
}

pub(crate) fn revalidate(c: &Connection, expected: &Session, route: &str) -> Result<()> {
    let current = get_session(c, expected.id)?;
    if *expected != current {
        return Err(AppError::Conflict.into());
    }
    if !eligible(c, &current, route)? {
        return Err(AppError::Forbidden.into());
    }
    Ok(())
}

pub(super) fn insert_root(tx: &Transaction<'_>, session: &Session) -> Result<()> {
    tx.execute("INSERT INTO sessions(id, project_id, root_id, selected_branch_id, name, title, config, created_at, updated_at, usage)
        VALUES (?1,?2,?1,?3,?4,?5,?6,?7,?7,?8)", params![session.id.to_string(), session.project_id.to_string(),
        session.selected_branch_id.to_string(), session.name, session.title, encode(&session.config)?, session.created_at, encode(&Usage::default())?]).map_err(db)?;
    tx.execute(
        "INSERT INTO branches(id, session_id) VALUES (?1,?2)",
        params![
            session.selected_branch_id.to_string(),
            session.id.to_string()
        ],
    )
    .map_err(db)?;
    workspaces::bind_in(tx, session.id, session.project_id)
}

pub(super) fn authorize(
    c: &Connection,
    session: SessionId,
    expected_branch: Option<BranchId>,
    route: &str,
    access: &Access,
) -> Result<Session> {
    let session = get_session(c, session)?;
    if expected_branch.is_some_and(|branch| branch != session.selected_branch_id) {
        return Err(AppError::Conflict.into());
    }
    let allowed = if !matches!(access, Access::Edit) && session.parent_id.is_some() {
        collaboration::visible_member(c, &session, route)?
    } else {
        allows_input(c, &session, route, false)?
    };
    if !allowed {
        return Err(AppError::Forbidden.into());
    }
    Ok(session)
}

pub(super) enum Access {
    Read,
    Edit,
}

impl super::writer::Sessions {
    /// Publish only after the new branch and any input have committed.
    pub(super) fn publish_root(
        &mut self,
        catalog: &mut CatalogPublication,
        owner: SessionOwner,
        row: Arc<SessionSummary>,
    ) {
        let id = row.session.id;
        if let Some(mut previous) = self.active.insert(id, owner) {
            previous.publication.deleted();
            self.member_roots.insert(id);
        } else {
            catalog.created(&row.session);
        }
        self.changes.insert(id, row);
    }
}

impl Store {
    pub(crate) async fn create_root(
        &self,
        request: RootRequest,
        prepared: crate::worktree::PreparedBranch,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<BranchScope> {
        let RootRequest {
            id,
            project,
            config,
            child_model,
            first,
        } = request;
        let control = self.control.clone();
        let wake = self.input_changes.clone();
        self.writer_call(move |c, owners| {
            let _permit = permit;
            let flags = control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            if flags.is_stopping_scope(id, id) {
                return Err(AppError::Busy.into());
            }
            let (owners, catalog) = owners.sessions_and_catalog()?;

            let tx = c.transaction().map_err(db)?;
            let staged = (|| {
                let proposed = configured_root(id, project, config);
                let requested_model = proposed.config.model.as_str();
                match get_session(&tx, id) {
                    Ok(existing) => {
                        super::workspaces::check_branch(&tx, id, &prepared)?;
                        let owner = owners.load(&tx, scope(&existing))?;
                        owner.publication.check_valid()?;
                        if let Some((item, input)) = &first {
                            let receipt = start_receipt(&tx, &proposed, child_model.as_deref(), *item, input)?;
                            return Ok((receipt, None));
                        }
                        if get_project(&tx, project)?.archived || bot_management::owns_project(&tx, project)? {
                            return Err(AppError::Forbidden.into());
                        }
                        if !workspaces::same_creation(&tx, &existing, &proposed, project)?
                            || super::collaboration::child_model(&tx, id)?.as_ref().map(|m| m.as_str()) != child_model.as_deref()
                        {
                            return Err(AppError::Conflict.into());
                        }
                        let existing = scope(&existing);
                        Ok((existing, None))
                    }
                    Err(AshError::App(AppError::NotFound)) => {
                        if get_project(&tx, project)?.archived || bot_management::owns_project(&tx, project)? {
                            return Err(AppError::Forbidden.into());
                        }
                        if owners.active.contains_key(&id) {
                            return Err(AppError::StorageUnavailable.into());
                        }
                        insert_root(&tx, &proposed)?;
                        if let Some(model) = &child_model {
                            tx.execute("INSERT INTO session_child_models(session_id,model) VALUES(?1,?2)",
                                params![id.to_string(), model]).map_err(db)?;
                        }
                        super::workspaces::install_branch(&tx, id, project, &prepared)?;
                        let target = scope(&proposed);
                        if let Some((item, input)) = &first {
                            if enqueue_user(&tx, target, *item, input, InputMode::Followup, &proposed.created_at, true)?.is_none() {
                                return Err(AppError::Conflict.into());
                            }
                            tx.execute(
                                "INSERT INTO session_starts (session_id,project_id,model,branch_id,input_item_id,child_model)
                                 VALUES (?1,?2,?3,?4,?5,?6)",
                                params![id.to_string(), project.to_string(), requested_model,
                                    target.branch_id.to_string(), item.to_string(), child_model],
                            ).map_err(db)?;
                        }
                        let owner = SessionOwner::boot_in(&tx, target, true)?;
                        let row = session::summary::stored(&tx, id)?;
                        Ok((target, Some((owner, row))))
                    }
                    Err(error) => Err(error),
                }
            })();
            if let Ok((target, None)) = staged {
                return super::transaction::rollback(tx, Ok(target));
            }
            let (target, owner) = commit_staged(tx, staged).inspect_err(|error| {
                if matches!(error, AshError::App(AppError::OutcomeUnknown)) {
                    catalog.invalidate();
                }
            })?;
            if let Some((owner, row)) = owner {
                owners.publish_root(catalog, owner, row);
                if first.is_some() { wake.ready.notify_one(); }
            }
            Ok(target)
        })
        .await
    }

    pub(crate) async fn fork_input(&self, scope: BranchScope, item: ItemId) -> Result<Input> {
        self.read(move |c| {
            let source = get_session(c, scope.session_id)?;
            if !allowed(c, &source)? {
                return Err(AppError::Forbidden.into());
            }
            super::session::fork::original(c, scope, item)
        })
        .await
    }

    pub(crate) async fn fork_send(
        &self,
        source: BranchId,
        anchor: ItemId,
        expected: crate::session_publication::Position,
        item: ItemId,
        input: Input,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<()> {
        let control = self.control.clone();
        let wake = self.input_changes.clone();
        self.writer_call(move |c, owners| {
            let _permit = permit;
            let flags = control.read();
            let (owners, catalog) = owners.sessions_and_catalog()?;

            let tx = c.transaction().map_err(db)?;
            let session = session_for_branch(&tx, source)?;
            if !allowed(&tx, &session)? {
                return Err(AppError::Forbidden.into());
            }
            let target = BranchScope {
                session_id: session.id,
                branch_id: uuid::Uuid::new_v5(
                    &source.into(),
                    format!("edit/{anchor}/{expected}/{item}").as_bytes(),
                )
                .into(),
            };
            if session.selected_branch_id != source {
                // A successful fork has already moved the selection away from the source.
                if replay_user(&tx, target, item, &input, InputMode::Followup)? {
                    return super::transaction::rollback(tx, Ok(()));
                }
                return Err(AppError::Conflict.into());
            }
            let current = owners.load(&tx, scope(&session))?;
            current.publication.check_valid()?;
            if flags.shutdown
                || flags.is_stopping(&session)
                || current.publication.has_running_tasks()
            {
                return Err(AppError::Busy.into());
            }
            let staged = (|| {
                super::session::fork::select(&tx, &session, target, anchor, expected)?;
                enqueue_user(
                    &tx,
                    target,
                    item,
                    &input,
                    InputMode::Followup,
                    &super::now(),
                    true,
                )?
                .ok_or(AppError::Conflict)?;
                let owner = SessionOwner::load_text_in(&tx, target, true)?;
                let row = session::summary::stored(&tx, session.id)?;
                Ok((owner, row))
            })();
            let (owner, row) = commit_staged(tx, staged).inspect_err(|err| {
                if matches!(err, AshError::App(AppError::OutcomeUnknown)) {
                    current.publication.invalidate();
                }
            })?;
            owners.publish_root(catalog, owner, row);
            wake.ready.notify_one();
            Ok(())
        })
        .await
    }

    pub(crate) async fn copy_session(
        &self,
        source: SessionId,
        destination: SessionId,
        anchor: Option<ItemId>,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<()> {
        let control = self.control.clone();
        self.writer_call(move |c, owners| {
            let _permit = permit;
            let flags = control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            let (owners, catalog) = owners.sessions_and_catalog()?;

            let tx = c.transaction().map_err(db)?;
            let staged = (|| {
                let source = get_session(&tx, source)?;
                if !allowed(&tx, &source)? {
                    return Err(AppError::Forbidden.into());
                }
                if let Some(current) = owners.active.get(&source.id) {
                    current.check_scope(scope(&source))?;
                    current.publication.check_valid()?;
                }
                let Some(target) =
                    session_copy::copy_in(&tx, &source, destination, anchor, || {
                        if flags.is_stopping(&source)
                            || flags.is_stopping_scope(destination, destination)
                        {
                            return Err(AppError::Busy.into());
                        }
                        if owners.active.contains_key(&destination) {
                            return Err(AppError::StorageUnavailable.into());
                        }
                        Ok(())
                    })?
                else {
                    if let Some(owner) = owners.active.get(&destination) {
                        owner.publication.check_valid()?;
                    }
                    return Ok(None);
                };
                let owner = SessionOwner::boot_in(&tx, target, true)?;
                Ok(Some((owner, session::summary::stored(&tx, destination)?)))
            })();
            if matches!(staged, Ok(None)) {
                return super::transaction::rollback(tx, Ok(()));
            }
            let committed = commit_staged(tx, staged).inspect_err(|error| {
                if matches!(error, AshError::App(AppError::OutcomeUnknown)) {
                    catalog.invalidate();
                }
            })?;
            if let Some((owner, row)) = committed {
                owners.publish_root(catalog, owner, row);
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn read_session(
        &self,
        id: SessionId,
        route: Arc<str>,
    ) -> Result<Arc<SessionSummary>> {
        self.access_session(
            id,
            None,
            route,
            Access::Read,
            move |c, sessions, session, flags| {
                let stopping = flags.is_stopping(&session);
                session::summary::current(c, sessions.active.get(&id), session, stopping)
            },
        )
        .await
    }

    pub(crate) async fn item_detail(
        &self,
        scope: BranchScope,
        route: Arc<str>,
        item: ItemId,
    ) -> Result<Option<session::ItemDetail>> {
        self.access_session(
            scope.session_id,
            Some(scope.branch_id),
            route,
            Access::Read,
            move |c, sessions, _, _| {
                session::item_detail(sessions.active.get(&scope.session_id), c, scope, item)
            },
        )
        .await
    }

    pub(crate) async fn edit_root<T: Send + 'static>(
        &self,
        session: SessionId,
        expected_branch: Option<BranchId>,
        route: Arc<str>,
        read: impl FnOnce(&mut Connection, &mut SessionOwner, Session, bool) -> Result<T>
            + Send
            + 'static,
    ) -> Result<T> {
        self.access_session(
            session,
            expected_branch,
            route,
            Access::Edit,
            move |c, sessions, session, flags| {
                let stopping = flags.is_stopping(&session);
                read(c, sessions.load(c, scope(&session))?, session, stopping)
            },
        )
        .await
    }

    // Authorization and data must come from the same committed SQLite snapshot.
    async fn read_selected<T: Send + 'static>(
        &self,
        session: SessionId,
        expected_branch: Option<BranchId>,
        route: Arc<str>,
        read: impl FnOnce(&Connection, BranchScope) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let control = self.control.clone();
        self.read(move |c| {
            if control.read().shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            let session = authorize(c, session, expected_branch, &route, &Access::Read)?;
            read(c, scope(&session))
        })
        .await
    }

    pub(crate) async fn history(
        &self,
        scope: BranchScope,
        route: Arc<str>,
        read: session::HistoryRead,
    ) -> Result<session::HistoryPage> {
        self.read_selected(
            scope.session_id,
            Some(scope.branch_id),
            route,
            move |c, scope| session::history(c, scope, read),
        )
        .await
    }

    pub(crate) async fn queue_page(
        &self,
        scope: BranchScope,
        route: Arc<str>,
        after: session::QueueCursor,
        version: u64,
    ) -> Result<session::QueuePage> {
        self.read_selected(
            scope.session_id,
            Some(scope.branch_id),
            route,
            move |c, scope| session::queue_page(c, scope, after, version),
        )
        .await
    }

    pub(crate) async fn copy_target(
        &self,
        scope: BranchScope,
        route: Arc<str>,
        anchor: ItemId,
    ) -> Result<Option<session::CopyTarget>> {
        self.read_selected(
            scope.session_id,
            Some(scope.branch_id),
            route,
            move |c, scope| session::copy_target(c, scope, anchor),
        )
        .await
    }

    pub(crate) async fn watch_session(
        &self,
        scope: BranchScope,
        route: Arc<str>,
    ) -> Result<crate::session_publication::OpeningWatch> {
        let mut opening = self
            .access_session(
                scope.session_id,
                Some(scope.branch_id),
                route,
                Access::Read,
                |c, sessions, session, flags| session::watch(c, sessions, session, flags),
            )
            .await?;
        self.release_on_drop(&mut opening.stream);
        Ok(opening)
    }

    pub(super) async fn access_session<T: Send + 'static>(
        &self,
        session: SessionId,
        expected_branch: Option<BranchId>,
        route: Arc<str>,
        access: Access,
        read: impl FnOnce(
                &mut Connection,
                &mut super::writer::Sessions,
                Session,
                &super::LiveControl,
            ) -> Result<T>
            + Send
            + 'static,
    ) -> Result<T> {
        let control = self.control.clone();
        self.writer_call(move |c, owners| {
            let flags = control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            let session = authorize(c, session, expected_branch, &route, &access)?;
            read(c, owners.sessions()?, session, &flags)
        })
        .await
    }

    pub(crate) async fn dispatch_candidates(
        &self,
        route: Arc<str>,
        catalog: Option<crate::models::SharedCatalog>,
    ) -> Result<Vec<(Session, ItemId)>> {
        self.writer_call(move |c, owners| {
            let owners = owners.sessions()?;
            let sessions = query(
                c,
                &format!(
                    "SELECT {}, b.session_id IS NOT NULL AND b.model_override IS NULL AS follows_default
                FROM sessions s LEFT JOIN bots b ON b.session_id=s.id
                WHERE s.dispatch_state IN ('queued','resume') AND s.execution_id IS NULL
                ORDER BY s.updated_at, s.id",
                    super::SESSION_FIELDS
                ),
                [],
                |row| Ok((super::session(row)?, row.get::<_, bool>("follows_default")?)),
            )?;
            let mut candidates = Vec::new();
            for (mut session, follows_default) in sessions {
                if eligible(c, &session, &route)? {
                    if let Some(entry) = first_start_input(c, scope(&session))? {
                        if let Some(catalog) = catalog.as_ref().filter(|_| follows_default) {
                            let selected = catalog.read().selected.clone();
                            if selected != session.config.model.as_str() {
                                let owner = owners.load(c, scope(&session))?;
                                bot_management::follow_default(c, owner, &mut session, selected)?;
                            }
                        }
                        candidates.push((session, entry.id));
                    }
                }
            }
            Ok(candidates)
        })
        .await
    }

    pub(crate) async fn read_attachment(
        &self,
        session: SessionId,
        expected_branch: Option<BranchId>,
        item: ItemId,
        index: u64,
        route: Arc<str>,
    ) -> Result<crate::Attachment> {
        self.read_selected(session, expected_branch, route, move |c, scope| {
            session::attachment(c, scope, item, index)
        })
        .await
    }

    pub(crate) async fn promote_input(
        &self,
        branch: BranchId,
        item: ItemId,
        execution: ExecutionId,
        route: Arc<str>,
    ) -> Result<()> {
        let control = self.control.clone();
        self.writer_call(move |c, owners| {
            let flags = control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            let session = session_for_branch(c, branch)?;
            if !allows_input(c, &session, &route, true)? {
                return Err(AppError::Forbidden.into());
            }
            if scope(&session).branch_id != branch {
                return Err(AppError::Conflict.into());
            }
            if flags.is_stopping(&session) {
                return Err(AppError::Busy.into());
            }
            let owner = owners.sessions()?.load(c, scope(&session))?;
            owner.promote(c, execution, item)
        })
        .await
    }

    pub(crate) async fn submit_input(
        &self,
        branch: BranchId,
        item: ItemId,
        input: Input,
        mode: InputMode,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
        route: Arc<str>,
    ) -> Result<()> {
        let control = self.control.clone();
        let wake = self.input_changes.clone();
        self.writer_call(move |c, owners| {
            let _permit = permit;
            let owners = owners.sessions()?;
            let flags = control.read();
            let current = session_for_branch(c, branch)?;
            if flags.is_stopping(&current) {
                return Err(AppError::Busy.into());
            }
            if !allows_input(c, &current, &route, false)? {
                return Err(AppError::Forbidden.into());
            }
            let target = scope(&current);
            if branch != target.branch_id {
                return Err(AppError::Conflict.into());
            }
            let owner = owners.load(c, target)?;
            if owner.send(c, target, item, &input, mode)? {
                wake.ready.notify_one();
            }
            Ok(())
        })
        .await
    }
}
