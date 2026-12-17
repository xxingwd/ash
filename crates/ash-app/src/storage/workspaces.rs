//! Durable resource references, separate from product ownership and control topology.
use super::{db, get_project, id, project, Result, Store};
use crate::{Project, Session};
use ash_core::{AppError, ProjectId, SessionId};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::path::PathBuf;

pub(super) fn stats_workspace(c: &Connection, session: SessionId) -> Result<(ProjectId, PathBuf)> {
    c.query_row(
        "SELECT p.id, p.directory FROM session_workspaces sw JOIN projects p ON p.id=sw.project_id WHERE sw.session_id=?1",
        [session.to_string()],
        |r| Ok((id(r, "id")?, PathBuf::from(r.get::<_, String>("directory")?))),
    ).map_err(db)
}

pub(super) fn project_in(c: &Connection, session: SessionId) -> Result<ProjectId> {
    c.query_row(
        "SELECT project_id FROM session_workspaces WHERE session_id=?1",
        [session.to_string()],
        |row| id(row, "project_id"),
    )
    .map_err(db)
}

pub(super) fn bind_in(tx: &Transaction<'_>, session: SessionId, project: ProjectId) -> Result<()> {
    get_project(tx, project)?;
    tx.execute(
        "INSERT INTO session_workspaces(session_id,project_id) VALUES(?1,?2)",
        params![session.to_string(), project.to_string()],
    )
    .map_err(db)?;
    Ok(())
}

pub(super) fn same_creation(
    c: &Connection,
    existing: &Session,
    proposed: &Session,
    workspace: ProjectId,
) -> Result<bool> {
    Ok(existing.project_id == proposed.project_id
        && existing.parent_id == proposed.parent_id
        && existing.root_id == proposed.root_id
        && existing.origin == proposed.origin
        && existing.config == proposed.config
        && project_in(c, existing.id)? == workspace)
}

pub(crate) struct ExecutionWorkspace {
    pub directory: PathBuf,
    pub bot: bool,
    pub parent_role: Option<ash_agent::Profile>,
}

impl Store {
    pub(crate) async fn execution_workspace(
        &self,
        session: SessionId,
    ) -> Result<ExecutionWorkspace> {
        self.call(move |c| {
            c.query_row(
                "SELECT p.directory, bot.session_id IS NOT NULL,
                        CASE WHEN s.parent_id IS NOT NULL AND bot.session_id IS NULL THEN root.config END
                 FROM sessions s JOIN sessions root ON root.id=s.root_id
                 JOIN session_workspaces w ON w.session_id=s.id JOIN projects p ON p.id=w.project_id
                 LEFT JOIN bots bot ON bot.session_id=root.id WHERE s.id=?1",
                [session.to_string()],
                |row| {
                    let parent = row.get::<_,Option<String>>(2)?.map(super::decode::<ash_agent::AgentConfig>).transpose()?;
                    Ok(ExecutionWorkspace {
                        directory: PathBuf::from(row.get::<_,String>(0)?),
                        bot: row.get(1)?,
                        parent_role: parent.and_then(|config|config.profile),
                    })
                },
            ).optional().map_err(db)?.ok_or(AppError::NotFound.into())
        }).await
    }

    pub(crate) async fn read_workspace(&self, session: SessionId) -> Result<Project> {
        self.read(move |c| workspace_in(c, session)).await
    }
}

pub(super) fn workspace_in(c: &rusqlite::Connection, session: SessionId) -> Result<Project> {
    c.query_row(
        "SELECT p.* FROM session_workspaces w JOIN projects p ON p.id=w.project_id WHERE w.session_id=?1",
        [session.to_string()], project,
    ).optional().map_err(db)?.ok_or(AppError::NotFound.into())
}
