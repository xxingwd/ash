//! Retire only a proved Flat session tree's own history and internal receipts.
use super::{db, Result};
use ash_core::{AppError, SessionId};
use rusqlite::{params, Transaction};

pub(super) fn retire_history_tree(
    tx: &Transaction<'_>,
    root: SessionId,
    members: &[SessionId],
) -> Result<()> {
    // Session selections, branch heads and history cuts have mutual references.
    // Check the final graph atomically, including any outside references.
    tx.pragma_update(None, "defer_foreign_keys", true)
        .map_err(db)?;
    let root_id = root.to_string();
    for &child in members.iter().filter(|&&id| id != root) {
        // Remove only internal receipts. Any unexpected outside FK must block
        // the entire deletion instead of being silently severed.
        let mut removed = 0;
        for sql in [
            "DELETE FROM flat_agent_creations WHERE child_id=?1 AND parent_id=?2",
            "DELETE FROM imported_agent_creations WHERE child_id=?1 AND parent_id=?2",
        ] {
            removed += tx
                .execute(sql, params![child.to_string(), &root_id])
                .map_err(db)?;
        }
        if removed != 1 {
            return Err(AppError::Conflict.into());
        }
        retire_session(tx, child)?;
    }
    retire_session(tx, root)
}

fn retire_session(tx: &Transaction<'_>, id: SessionId) -> Result<()> {
    let id = id.to_string();
    let scoped = [id.as_str()];
    for sql in [
        "DELETE FROM session_starts WHERE session_id=?1",
        "DELETE FROM queue WHERE session_id=?1",
        // The Item owns its attachment slots through ON DELETE CASCADE.
        "DELETE FROM items WHERE session_id=?1",
        "DELETE FROM branch_marks WHERE branch_id IN (SELECT id FROM branches WHERE session_id=?1)",
        "DELETE FROM history_spans WHERE session_id=?1",
        "DELETE FROM branches WHERE session_id=?1",
        "DELETE FROM session_workspaces WHERE session_id=?1",
    ] {
        tx.execute(sql, scoped).map_err(db)?;
    }
    let removed = tx
        .execute("DELETE FROM sessions WHERE id=?1", scoped)
        .map_err(db)?;
    if removed != 1 {
        return Err(AppError::Conflict.into());
    }
    Ok(())
}
