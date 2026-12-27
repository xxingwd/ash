//! Management of the Bot's own Web root. No external-thread or Turn lookup.
use super::{
    collaboration, commit_staged, db, decode, dispatch, encode, get_project, get_session, id,
    integer, query, session_access, session_controls, workspaces, Result, Store,
};
use crate::{
    bots::BotMutation, session::SessionOwner, session_publication::SessionSummary,
    BotConfiguration, BotProfile, CreateBot, Project, Session,
};
use ash_core::{AppError, AshError, ProjectId, SessionId};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::sync::Arc;
use tokio::sync::OwnedSemaphorePermit;

#[path = "bot_workspace.rs"]
mod workspace_path;
use workspace_path::WorkspacePath;

#[derive(Debug, Clone)]
pub struct BotView {
    pub session: Arc<SessionSummary>,
    pub configuration: BotConfiguration,
    pub workspace: Project,
    pub dispatch_enabled: bool,
}

struct Bot {
    enabled: bool,
    model: Option<String>,
}

fn main(c: &Connection, bot: SessionId) -> Result<Option<Bot>> {
    c.query_row(
        "SELECT enabled,model_override FROM bots WHERE session_id=?1",
        [bot.to_string()],
        |r| {
            Ok(Bot {
                enabled: r.get(0)?,
                model: r.get(1)?,
            })
        },
    )
    .optional()
    .map_err(db)
}

pub(super) fn owns_project(c: &Connection, project: ProjectId) -> Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM bot_workspaces WHERE project_id=?1)",
        [project.to_string()],
        |r| r.get(0),
    )
    .map_err(db)
}

pub(super) fn admits(
    c: &Connection,
    session: &Session,
    _route: &str,
    dispatch: bool,
) -> Result<bool> {
    let Some(bot) = main(c, session.id)? else {
        return Ok(false);
    };
    if (dispatch && !bot.enabled)
        || session.config
            != bot_agent_config(
                bot.model
                    .as_deref()
                    .unwrap_or(session.config.model.as_str()),
            )?
    {
        return Ok(false);
    }
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM bot_workspaces WHERE project_id=?1 AND bot_id=?2)",
        params![session.project_id.to_string(), session.id.to_string()],
        |r| r.get(0),
    )
    .map_err(db)
}

/// Resolve a following Bot on the writer before preparing its next input.
/// The subsequent claim checks the new revision against this same snapshot.
pub(super) fn follow_default(
    c: &mut Connection,
    owner: &mut SessionOwner,
    session: &mut Session,
    selected: String,
) -> Result<()> {
    let model = ash_core::ModelId::new(selected);
    let tx = c.transaction().map_err(db)?;
    super::catalog::write_main_model(&tx, session, model.clone())?;
    tx.execute(
        "UPDATE sessions SET revision=revision+1 WHERE id=?1",
        [session.id.to_string()],
    )
    .map_err(db)?;
    let plan = owner.stage_catalog_metadata(&tx, false);
    let plan = commit_staged(tx, plan).inspect_err(|error| {
        if matches!(error, AshError::App(AppError::OutcomeUnknown)) {
            owner.publication.invalidate();
        }
    })?;
    session.config.model = model;
    session.revision += 1;
    owner.publication.publish(plan);
    Ok(())
}

fn bot_agent_config(route: &str) -> Result<ash_agent::AgentConfig> {
    Ok(ash_agent::AgentConfig::new(
        ash_core::ModelId::new(route),
        Some(ash_agent::Profile::builtin("bot")?),
        None,
    ))
}

fn save_grants(tx: &Transaction<'_>, bot: SessionId, projects: &[ProjectId]) -> Result<()> {
    tx.execute(
        "DELETE FROM bot_allowed_projects WHERE bot_id=?1",
        [bot.to_string()],
    )
    .map_err(db)?;
    for project in projects {
        let project = get_project(tx, *project)?;
        if project.archived || owns_project(tx, project.id)? {
            return Err(AppError::Forbidden.into());
        }
        tx.execute(
            "INSERT INTO bot_allowed_projects(bot_id,project_id) VALUES(?1,?2)",
            params![bot.to_string(), project.id.to_string()],
        )
        .map_err(db)?;
    }
    // A grant restored later must not revive a previously revoked return route.
    tx.execute(
        "DELETE FROM project_reports WHERE agent_id IN (
        SELECT l.agent_id FROM project_agent_links l JOIN sessions s ON s.id=l.agent_id
        WHERE l.creator_id=?1 AND NOT EXISTS (SELECT 1 FROM bot_allowed_projects a
        WHERE a.bot_id=l.creator_id AND a.project_id=s.project_id))",
        [bot.to_string()],
    )
    .map_err(db)?;
    Ok(())
}

fn view(
    c: &Connection,
    owner: Option<&SessionOwner>,
    session: Session,
    bot: Bot,
    stopping: bool,
) -> Result<BotView> {
    let id = session.id;
    let workspace = workspaces::project_in(c, id)?;
    let is_owner: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_workspaces WHERE project_id=?1 AND bot_id=?2)",
            params![workspace.to_string(), id.to_string()],
            |r| r.get(0),
        )
        .map_err(db)?;
    if session.root_id != id
        || session.parent_id.is_some()
        || session.project_id != workspace
        || !is_owner
    {
        return Err(AppError::Forbidden.into());
    }
    let name = session
        .title
        .clone()
        .unwrap_or_else(|| session.name.clone());
    Ok(BotView {
        session: super::session::summary::current(c, owner, session, stopping)?,
        configuration: BotConfiguration {
            name,
            model: bot.model,
            profile: BotProfile::builtin()?,
            allowed_projects: query(
                c,
                "SELECT project_id FROM bot_allowed_projects WHERE bot_id=?1 ORDER BY project_id",
                [id.to_string()],
                |r| super::id(r, "project_id"),
            )?,
            enabled: bot.enabled,
        },
        workspace: get_project(c, workspace)?,
        dispatch_enabled: dispatch::state(c, id)?.is_enabled(),
    })
}

impl Store {
    pub(crate) async fn is_bot_root(&self, bot: SessionId) -> Result<bool> {
        self.writer_call(move |c, owners| {
            owners.sessions()?;
            Ok(main(c, bot)?.is_some())
        })
        .await
    }

    pub(crate) async fn read_bots(&self, bot: Option<SessionId>) -> Result<Vec<BotView>> {
        let control = self.control.clone();
        self.writer_call(move |c, owners| {
            let flags = control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            let owners = owners.sessions()?;
            let ids = match bot {
                Some(bot) => vec![bot],
                None => query(
                    c,
                    "SELECT session_id FROM bots ORDER BY session_id",
                    [],
                    |r| id(r, "session_id"),
                )?,
            };
            ids.into_iter()
                .map(|id| {
                    let bot = main(c, id)?.ok_or(AppError::NotFound)?;
                    let session = get_session(c, id)?;
                    let stopping = flags.is_stopping(&session);
                    view(c, owners.active.get(&id), session, bot, stopping)
                })
                .collect()
        })
        .await
    }

    pub(crate) async fn create_bot(
        &self,
        request: CreateBot,
        route: Arc<str>,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Result<BotView> {
        let control = self.control.clone();
        let database = self.database.clone();
        self.writer_call(move |c, owners| {
            let _permit = permit;
            let flags = control.read();
            if flags.shutdown { return Err(AppError::StorageUnavailable.into()); }
            let id = request.id;
            let (owners, catalog) = owners.sessions_and_catalog()?;

            if let Some(bot) = main(c, id)? {
                let mut saved: CreateBot = c.query_row("SELECT creation_spec FROM bots WHERE session_id=?1", [id.to_string()], |r| decode(r.get(0)?)).map_err(db)?;
                // Profile is fixed by this binary, not by creation or editable configuration.
                saved.config.profile.clone_from(&request.config.profile);
                if saved != request { return Err(AppError::Conflict.into()); }
                let session = get_session(c, id)?;
                let stopping = flags.is_stopping(&session);
                return view(c, owners.active.get(&id), session, bot, stopping);
            }
            catalog.check_valid()?;
            let workspace = WorkspacePath::new(database.workspace_root()?, id);
            let directory = workspace.directory.to_str().ok_or(AppError::Forbidden)?;
            let project = ProjectId::from(uuid::Uuid::from(id));
            let tx = c.transaction().map_err(db)?;
            let staged = (|| {
                let occupied: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1)
                    OR EXISTS(SELECT 1 FROM projects WHERE id=?2 OR directory=?3)",
                    params![id.to_string(), project.to_string(), directory], |r| r.get(0)).map_err(db)?;
                if occupied || owners.active.contains_key(&id) { return Err(AppError::Conflict.into()); }
                tx.execute("INSERT INTO projects(id,directory,name,sort_order) VALUES(?1,?2,?3,(SELECT coalesce(max(sort_order),-1)+1 FROM projects))", params![project.to_string(), directory, &request.config.name]).map_err(db)?;
                let mut session = super::configured_root(id, project, bot_agent_config(request.config.model.as_deref().unwrap_or(&route))?);
                session.title = Some(request.config.name.clone());
                session_access::insert_root(&tx, &session)?;
                tx.execute("INSERT INTO bots(session_id,enabled,creation_spec,model_override) VALUES(?1,?2,?3,?4)",
                    params![id.to_string(), request.config.enabled, encode(&request)?, request.config.model]).map_err(db)?;
                tx.execute("INSERT INTO bot_workspaces(project_id,bot_id) VALUES(?1,?2)", params![project.to_string(), id.to_string()]).map_err(db)?;
                save_grants(&tx, id, &request.config.allowed_projects)?;
                if !request.config.enabled { dispatch::set(&tx, id, dispatch::DispatchState::Paused)?; }
                let owner = SessionOwner::boot_in(&tx, session_access::scope(&session), true)?;
                let bot = main(&tx, id)?.ok_or(AppError::NotFound)?;
                let view = view(&tx, Some(&owner), session, bot, false)?;
                // A failed commit can leave an empty workspace. Retrying adopts
                // that directory; cleanup must never remove user files.
                workspace.provision()?;
                Ok((owner, view))
            })();
            let (owner, view) = commit_staged(tx, staged).inspect_err(|error| {
                if matches!(error, AshError::App(AppError::OutcomeUnknown)) { catalog.invalidate(); }
            })?;
            owners.active.insert(id, owner);
            catalog.bot_created(view.session.clone());
            catalog.bots_updated();
            Ok(view)
        }).await
    }

    pub(crate) async fn mutate_bot(
        &self,
        id: SessionId,
        mutation: BotMutation,
        route: Arc<str>,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Result<BotView> {
        let store = self.clone();
        self.writer_call(move |c, owners| {
            let _permit = permit;
            let mut flags = store.control.write();
            if flags.shutdown { return Err(AppError::StorageUnavailable.into()); }
            let (owners, catalog) = owners.sessions_and_catalog()?;
            catalog.check_valid()?;

            let tx = c.transaction().map_err(db)?;
            let bot = main(&tx, id)?.ok_or(AppError::NotFound)?;
            let session = get_session(&tx, id)?;
            if flags.is_stopping(&session) { return Err(AppError::Busy.into()); }
            if !session_access::allows_web_bot(&tx, &session, &route, false)? {
                return Err(AppError::Forbidden.into());
            }
            let members = session_controls::members(&tx, id)?;
            session_controls::load_members(&tx,owners, members.keys().copied())?;
            #[cfg(target_os = "linux")]
            let mut revoked = Vec::new();
            let staged = (|| {
                let (enabled, resume, stop) = match mutation {
                    BotMutation::Enable(enabled) => {
                        if bot.enabled != enabled {
                            tx.execute("UPDATE bots SET enabled=?2 WHERE session_id=?1", params![id.to_string(), enabled]).map_err(db)?;
                            tx.execute("UPDATE sessions SET revision=revision+1 WHERE id=?1", [id.to_string()]).map_err(db)?;
                        }
                        (enabled, enabled, !enabled)
                    }
                    BotMutation::Configure { config, revision } => {
                        if revision != session.revision { return Err(AppError::Conflict.into()); }
                        if config.model != bot.model {
                            super::catalog::require_idle(&tx, id)?;
                            let model = config.model.as_deref().unwrap_or(&route);
                            super::catalog::write_main_model(&tx, &session, ash_core::ModelId::new(model))?;
                        }
                        save_grants(&tx, id, &config.allowed_projects)?;
                        tx.execute("UPDATE sessions SET title=?2,revision=revision+1 WHERE id=?1 AND revision=?3",
                            params![id.to_string(), config.name, integer(revision)?]).map_err(db)?;
                        tx.execute("UPDATE bots SET enabled=?2,model_override=?3 WHERE session_id=?1",
                            params![id.to_string(), config.enabled, config.model]).map_err(db)?;
                        (config.enabled, !bot.enabled && config.enabled, bot.enabled && !config.enabled)
                    }
                };
                let owner = &owners.active[&id];
                let mut plans = vec![(id, owner.stage_bot_management(&tx, enabled, resume)?)];
                for (&child, &active) in &members {
                    if child == id { continue; }
                    let child_session = get_session(&tx, child)?;
                    let child_owner = &owners.active[&child];
                    let plan = if !enabled {
                        child_owner.stage_pause(&tx)?
                    } else if !collaboration::workspace_permitted(&tx, &session, workspaces::project_in(&tx, child)?)? {
                        if active || child_owner.publication.has_running_tasks() { return Err(AppError::Busy.into()); }
                        #[cfg(target_os = "linux")]
                        revoked.push(child);
                        child_owner.stage_pause(&tx)?
                    } else if resume && collaboration::eligible_member(&tx, &child_session, &route)? {
                        if flags.is_stopping(&child_session) { return Err(AppError::Busy.into()); }
                        child_owner.stage_resume(&tx)?
                    } else {
                        None
                    };
                    if let Some(plan) = plan { plans.push((child, plan)); }
                }
                let session = get_session(&tx, id)?;
                let bot = main(&tx, id)?.ok_or(AppError::NotFound)?;
                let view = view(&tx, Some(owner), session, bot, !enabled)?;
                Ok((plans, view, stop, resume))
            })();
            let (plans, view, stop, resume) = commit_staged(tx, staged).inspect_err(|error| {
                if matches!(error, AshError::App(AppError::OutcomeUnknown)) {
                    catalog.invalidate();
                    for id in members.keys() {
                        if let Some(owner) = owners.active.get_mut(id) { owner.publication.invalidate(); }
                    }
                }
            })?;
            #[cfg(target_os = "linux")]
            for child in revoked { store.agent_terminals.cancel_scope(child); }
            for (owner, plan) in plans {
                owners.active.get_mut(&owner).ok_or(AppError::StorageUnavailable)?.publication.publish(plan);
            }
            // Runtime's existing root scope cancels and settles all descendants.
            owners.member_roots.insert(id);
            if stop { store.track_committed_stop(&mut flags, id); }
            if resume { store.input_changes.ready.notify_one(); }
            store.input_changes.schedules.notify_one();
            catalog.bots_updated();
            Ok(view)
        }).await
    }
}

#[cfg(test)]
#[path = "bot_management_tests.rs"]
mod tests;
