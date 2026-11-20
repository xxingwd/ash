//! Durable resource references, separate from product ownership and control topology.
use super::{db, get_project, id, project, Result, Store};
use crate::{Project, Session};
use ash_core::{AppError, AshError, ProjectId, SessionId};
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

pub(super) fn selected_in(
    c: &Connection,
    session: &Session,
    explicit: Option<ProjectId>,
) -> Result<ProjectId> {
    match (explicit, session.parent_id) {
        (Some(project), _) => Ok(project),
        (None, Some(parent)) => project_in(c, parent),
        (None, None) => Ok(session.project_id),
    }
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

impl Store {
    pub async fn internal_workspace(&self, project: ProjectId) -> Result<bool> {
        self.call(move |c| {
            c.query_row(
                "SELECT EXISTS(SELECT 1 FROM bot_workspaces WHERE project_id=?1)",
                [project.to_string()],
                |row| row.get(0),
            )
            .map_err(db)
        })
        .await
    }

    pub async fn workspace_sessions(&self, project: ProjectId) -> Result<Vec<Session>> {
        self.call(move |c| super::query(c, "SELECT s.* FROM sessions s JOIN session_workspaces w ON w.session_id=s.id WHERE w.project_id=?1 ORDER BY s.id LIMIT 200", [project.to_string()], super::session)).await
    }

    pub async fn prepare_creation_workspace(
        &self,
        value: Session,
        workspace: ProjectId,
    ) -> Result<Option<Project>> {
        self.call(move |c| match super::get_session(c, value.id) {
            Ok(existing) if same_creation(c, &existing, &value, workspace)? => Ok(None),
            Ok(_) => Err(AppError::Conflict.into()),
            Err(AshError::App(AppError::NotFound)) => get_project(c, workspace).map(Some),
            Err(error) => Err(error),
        })
        .await
    }

    /// Internal metadata read for an already loaded Session.
    pub async fn workspace_id(&self, session: SessionId) -> Result<ProjectId> {
        self.call(move |c| project_in(c, session)).await
    }

    pub async fn workspace(&self, session: SessionId) -> Result<Project> {
        self.call(move |c| {
            c.query_row(
                "SELECT p.* FROM session_workspaces w JOIN projects p ON p.id=w.project_id WHERE w.session_id=?1",
                [session.to_string()],
                project,
            )
            .optional()
            .map_err(db)?
            .ok_or(AppError::NotFound.into())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn explicit_creation_inserts_the_selected_workspace_without_rebinding() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let root = crate::tests::store_root(&store, directory.path()).await;
        let mut proposed = store.session(root).await.unwrap();
        proposed.id = SessionId::new();
        proposed.root_id = proposed.id;
        proposed.selected_branch_id = ash_core::BranchId::new();
        let workspace = store
            .register_project(directory.path().join("resource"), None)
            .await
            .unwrap();
        store
            .call(|c| {
                c.execute_batch(
                    "CREATE TEMP TRIGGER reject_rebinding BEFORE UPDATE ON session_workspaces
                     BEGIN SELECT RAISE(ABORT, 'workspace binding must be fixed at creation'); END;",
                )
                .map_err(db)
            })
            .await
            .unwrap();

        let id = proposed.id;
        store
            .create_session_with_workspace(proposed, Some(workspace.id))
            .await
            .unwrap();
        assert_eq!(store.workspace_id(id).await.unwrap(), workspace.id);
        store.close().await.unwrap();
    }
}
