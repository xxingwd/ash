use super::{db, Result};
use ash_core::{ProjectId, SessionId};
use rusqlite::{params, Connection, OptionalExtension};
pub(super) fn bot_enabled(c: &Connection, id: SessionId) -> Result<Option<bool>> {
    c.query_row(
        "SELECT enabled FROM bots WHERE session_id=?1",
        [id.to_string()],
        |row| row.get(0),
    )
    .optional()
    .map_err(db)
}

pub(super) fn workspace_allowed(
    c: &Connection,
    root: SessionId,
    workspace: ProjectId,
) -> Result<bool> {
    if bot_enabled(c, root)?.is_none() {
        return Ok(true);
    }
    if super::workspaces::project_in(c, root)? == workspace {
        return Ok(true);
    }
    let project = super::get_project(c, workspace)?;
    if project.archived {
        return Ok(false);
    }
    c.query_row("SELECT EXISTS(SELECT 1 FROM bot_allowed_projects a WHERE a.bot_id=?1 AND a.project_id=?2) AND NOT EXISTS(SELECT 1 FROM bot_workspaces w WHERE w.project_id=?2)", params![root.to_string(),workspace.to_string()], |row| row.get(0)).map_err(db)
}
