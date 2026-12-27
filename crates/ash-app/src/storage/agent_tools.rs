//! Model-facing reads and controls share the same authorization cut as their target.
use super::{
    collaboration, db, get_session, id, project, query, session, session_access, workspaces,
    Result, SESSION_FIELDS,
};
use crate::{host_tools::Binding, session_publication::OpeningWatch, Session};
use ash_core::{AppError, ProjectId, SessionId};
use rusqlite::{Connection, OptionalExtension};
use serde_json::json;

impl Binding {
    pub(super) fn caller(&self, c: &Connection) -> Result<Session> {
        let source = c.query_row(
            &format!("SELECT {SESSION_FIELDS} FROM sessions s WHERE id=?1 AND execution_id=?2 AND dispatch_state<>'paused'"),
            [self.source.scope.session_id.to_string(), self.execution.0.to_string()],
            session,
        ).optional().map_err(db)?.ok_or(AppError::Forbidden)?;
        if session_access::scope(&source) != self.source.scope
            || !session_access::eligible(c, &source, &self.route)?
        {
            return Err(AppError::Forbidden.into());
        }
        Ok(source)
    }

    pub(crate) async fn workspaces(self) -> Result<String> {
        self.store
            .clone()
            .read(move |c| {
                let caller = self.caller(c)?;
                let current = workspaces::project_in(c, caller.id)?;
                let projects = query(
                    c,
                    "SELECT p.id, COALESCE(w.worktree,p.directory) AS directory,p.name,p.archived FROM projects p JOIN session_workspaces w ON w.project_id=p.id
                 WHERE w.session_id=?1 AND NOT p.archived
                 UNION ALL
                 SELECT p.id,p.directory,p.name,p.archived FROM bot_allowed_projects a JOIN projects p ON p.id=a.project_id
                 WHERE a.bot_id=?1 AND p.id<>?2 AND NOT p.archived
                 AND NOT EXISTS(SELECT 1 FROM bot_workspaces b WHERE b.project_id=p.id)
                 ORDER BY id",
                    [caller.id.to_string(), current.to_string()],
                    project,
                )?;
                let rows: Vec<_> = projects.into_iter().map(|p| json!({
                "workspace":p.id, "name":p.name, "directory":p.directory, "current":p.id==current
            })).collect();
                Ok(json!(rows).to_string())
            })
            .await
    }

    pub(crate) async fn agents(self, workspace: Option<ProjectId>) -> Result<String> {
        self.store.clone().read(move |c| {
            let caller = self.caller(c)?;
            if let Some(project) = workspace {
                if !collaboration::workspace_permitted(c, &caller, project)? {
                    return Err(AppError::Forbidden.into());
                }
            }
            // Only managed edges. A workspace grant never exposes other roots or siblings.
            let rows = query(c,
                "SELECT s.id, s.name, w.project_id, s.execution_id IS NOT NULL AS running,
                    s.dispatch_state, (SELECT count(*) FROM queue q WHERE q.session_id=s.id
                      AND q.branch_id=s.selected_branch_id) AS queued
                 FROM sessions s JOIN session_workspaces w ON w.session_id=s.id
                 JOIN projects p ON p.id=w.project_id
                 WHERE s.root_id=?1 AND NOT s.archived AND NOT p.archived
                   AND (s.id=?2 OR s.id=?1 OR (s.parent_id=?2 AND EXISTS(
                     SELECT 1 FROM flat_agent_creations a WHERE a.parent_id=?2 AND a.child_id=s.id)))
                   AND (?3 IS NULL OR p.id=?3)
                   AND (p.id=?4 OR EXISTS(SELECT 1 FROM bot_allowed_projects a
                     WHERE a.bot_id=?2 AND a.project_id=p.id))
                 ORDER BY s.created_at,s.id",
                rusqlite::params![self.root.to_string(), caller.id.to_string(), workspace.map(|id|id.to_string()),
                  workspaces::project_in(c,caller.id)?.to_string()],
                |row| {
                    let agent: SessionId = id(row,"id")?;
                    let relation = if agent==caller.id {"self"} else if agent==self.root {"parent"} else {"child"};
                    let status = if row.get::<_,bool>("running")? {"running".to_owned()} else {row.get::<_,String>("dispatch_state")?};
                    Ok(json!({"agent_id": agent, "name":row.get::<_,String>("name")?,
                      "relation":relation,"workspace":id::<ProjectId>(row,"project_id")?,
                      "status":status, "queued":row.get::<_,u32>("queued")?}))
                })?;
            Ok(json!(rows).to_string())
        }).await
    }

    pub(crate) async fn observe_agent(
        self,
        target: SessionId,
        interrupt: bool,
    ) -> Result<Option<OpeningWatch>> {
        let store = self.store.clone();
        let mut opening = store
            .writer_call(move |c, owners| {
                let caller = self.caller(c)?;
                let child = get_session(c, target)?;
                if !(caller.parent_id == Some(target) && !interrupt)
                    && !collaboration::eligible_child(c, &caller, &child, &self.route)?
                {
                    return Err(AppError::Forbidden.into());
                }
                let scope = session_access::scope(&child);
                let owner = owners.sessions()?.load(c, scope)?;
                if owner.publication.execution().is_none()
                    && (interrupt || session::first_start_input(c, scope)?.is_none())
                {
                    return Ok(None);
                }
                let opening = owner.publication.open_current()?;
                if interrupt {
                    if let Some(execution) = opening.snapshot().baseline.execution_id {
                        owner.cancel_execution(c, execution)?;
                    }
                }
                Ok(Some(opening))
            })
            .await?;
        if let Some(opening) = &mut opening {
            store.release_on_drop(&mut opening.stream);
        }
        Ok(opening)
    }
}
