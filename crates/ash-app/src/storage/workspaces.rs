//! Durable resource references, separate from product ownership and control topology.
use super::{db, get_project, id, project, Result, Store};
use crate::worktree::{GitBranch, PreparedBranch, Worktrees};
use crate::{Project, Session};
use ash_core::{AppError, ProjectId, SessionId};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::path::PathBuf;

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
    project: PathBuf,
    worktree: Option<(PathBuf, String)>,
    pub bot: bool,
    pub parent_role: Option<ash_agent::Profile>,
}

impl ExecutionWorkspace {
    pub async fn directory(self, provider: Option<&Worktrees>) -> Result<PathBuf> {
        let Some((path, name)) = self.worktree else {
            return Ok(self.project);
        };
        Worktrees::required(provider)?
            .verify(&self.project, &path, &name)
            .await?;
        Ok(path)
    }
}

impl Store {
    pub(crate) async fn execution_workspace(
        &self,
        session: SessionId,
    ) -> Result<ExecutionWorkspace> {
        self.call(move |c| {
            c.query_row(
                "SELECT p.directory, bot.session_id IS NOT NULL,
                        CASE WHEN s.parent_id IS NOT NULL AND bot.session_id IS NULL THEN root.config END, w.worktree, w.git_branch
                 FROM sessions s JOIN sessions root ON root.id=s.root_id
                 JOIN session_workspaces w ON w.session_id=s.id JOIN projects p ON p.id=w.project_id
                 LEFT JOIN bots bot ON bot.session_id=root.id WHERE s.id=?1",
                [session.to_string()],
                |row| {
                    let parent = row.get::<_,Option<String>>(2)?.map(super::decode::<ash_agent::AgentConfig>).transpose()?;
                    Ok(ExecutionWorkspace {
                        project: PathBuf::from(row.get::<_,String>(0)?),
                        worktree: row.get::<_,Option<String>>(3)?.map(|path| row.get(4).map(|name|(PathBuf::from(path),name))).transpose()?,
                        bot: row.get(1)?,
                        parent_role: parent.and_then(|config|config.profile),
                    })
                },
            ).optional().map_err(db)?.ok_or(AppError::NotFound.into())
        }).await
    }

    pub(crate) async fn workspace_paths(&self) -> Result<Vec<PathBuf>> {
        self.read(|c| super::query(c,
            "SELECT directory FROM projects UNION SELECT worktree FROM session_workspaces WHERE worktree IS NOT NULL",
            [], |row| row.get::<_,String>(0).map(PathBuf::from)
        )).await
    }

    pub(crate) async fn read_workspace(&self, session: SessionId) -> Result<Project> {
        self.read(move |c| workspace_in(c, session)).await
    }
}

pub(super) fn workspace_in(c: &rusqlite::Connection, session: SessionId) -> Result<Project> {
    c.query_row(
        "SELECT p.id, COALESCE(w.worktree,p.directory) AS directory, p.name, p.archived FROM session_workspaces w JOIN projects p ON p.id=w.project_id WHERE w.session_id=?1",
        [session.to_string()], project,
    ).optional().map_err(db)?.ok_or(AppError::NotFound.into())
}

impl Store {
    /// Git runs outside the writer. Serialize provisioning through the commit so
    /// concurrent replays of one session never try to add the same branch twice.
    pub(crate) async fn prepare_branch(
        &self,
        id: SessionId,
        project: ProjectId,
        branch: GitBranch,
        worktrees: Option<&Worktrees>,
        authorize: impl FnOnce(&Connection) -> Result<()> + Send + 'static,
    ) -> Result<PreparedBranch> {
        let GitBranch::New { name, base } = branch else {
            return Ok(PreparedBranch::Current);
        };
        let worktrees = Worktrees::required(worktrees)?;
        let guard = worktrees.provisioning.clone().lock_owned().await;
        let dir = self
            .read(move |c| {
                authorize(c)?;
                super::ensure_session_id_available(c, id)?;
                if c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1)",
                    [id.to_string()],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(db)?
                {
                    return Ok(None);
                }
                let p = get_project(c, project)?;
                if p.archived || super::bot_management::owns_project(c, project)? {
                    return Err(AppError::Forbidden.into());
                }
                Ok(Some(p.directory))
            })
            .await?;
        match dir {
            None => Ok(PreparedBranch::Replay { name, base }),
            Some(dir) => worktrees.create(dir, id, name, base, guard).await,
        }
    }
}

pub(super) fn check_branch(
    c: &Connection,
    id: SessionId,
    requested: &PreparedBranch,
) -> Result<()> {
    let existing: (Option<String>, Option<String>) = c
        .query_row(
            "SELECT git_branch,git_base FROM session_workspaces WHERE session_id=?1",
            [id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(db)?;
    let expected = match requested {
        PreparedBranch::Current => (None, None),
        PreparedBranch::Replay { name, base } | PreparedBranch::New { name, base, .. } => {
            (Some(name), base.as_ref())
        }
    };
    if (existing.0.as_ref(), existing.1.as_ref()) != expected {
        return Err(AppError::Conflict.into());
    }
    Ok(())
}

pub(super) fn install_branch(
    tx: &Transaction<'_>,
    id: SessionId,
    project_id: ProjectId,
    prepared: &PreparedBranch,
) -> Result<()> {
    match prepared {
        PreparedBranch::Current => Ok(()),
        PreparedBranch::Replay { .. } => Err(AppError::Conflict.into()),
        PreparedBranch::New {
            project,
            name,
            base,
            path,
            ..
        } => {
            if get_project(tx, project_id)?.directory != *project {
                return Err(AppError::Conflict.into());
            }
            tx.execute(
                "UPDATE session_workspaces SET git_branch=?2,worktree=?3,git_base=?4 WHERE session_id=?1",
                params![
                    id.to_string(),
                    name,
                    path.to_str().ok_or(AppError::Forbidden)?,
                    base
                ],
            )
            .map_err(db)?;
            Ok(())
        }
    }
}

pub(super) fn inherit(tx: &Transaction<'_>, from: SessionId, to: SessionId) -> Result<()> {
    tx.execute(
        "UPDATE session_workspaces AS dest SET (git_branch,worktree,git_base)=(
            SELECT git_branch,worktree,git_base FROM session_workspaces
            WHERE session_id=?1 AND project_id=dest.project_id
         ) WHERE session_id=?2",
        params![from.to_string(), to.to_string()],
    )
    .map_err(db)?;
    Ok(())
}
