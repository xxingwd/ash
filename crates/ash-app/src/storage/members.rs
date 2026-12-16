//! Full same-root member summaries, refreshed at a committed writer cut.
use super::{collaboration, query, session, LiveControl, Result};
use crate::{session::SessionOwner, session_publication::SessionSummary, Session};
use ash_core::{AppError, SessionId};
use rusqlite::Connection;
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

pub(super) fn refresh(
    c: &Connection,
    owners: &mut HashMap<SessionId, SessionOwner>,
    root: SessionId,
    route: &str,
    flags: &LiveControl,
    detail: &mut BTreeSet<SessionId>,
) -> Result<()> {
    let sessions = query(
        c,
        "SELECT * FROM sessions WHERE root_id=?1 ORDER BY created_at,id",
        [root.to_string()],
        session,
    )?;
    let ids: Vec<_> = sessions.iter().map(|s| s.id).collect();
    let rows = read(c, owners, root, sessions, route, flags).inspect_err(|_| {
        for id in &ids {
            if let Some(owner) = owners.get_mut(id) {
                owner.publication.invalidate();
            }
        }
    })?;
    for id in ids {
        if let Some(owner) = owners.get_mut(&id) {
            if owner.publication.stage_members(&rows) {
                detail.insert(id);
            }
        }
    }
    Ok(())
}

fn read(
    c: &Connection,
    owners: &HashMap<SessionId, SessionOwner>,
    root: SessionId,
    sessions: Vec<Session>,
    route: &str,
    flags: &LiveControl,
) -> Result<Vec<Arc<SessionSummary>>> {
    if sessions.len() <= 1 {
        return Ok(Vec::new());
    }
    let parent = sessions
        .iter()
        .find(|s| s.id == root)
        .ok_or(AppError::NotFound)?;
    // A readable root without managed children has no peers to publish.
    if !collaboration::allows_managed_root(c, parent, route, false)? {
        return Ok(Vec::new());
    }
    let project = parent.project_id;
    let mut rows = Vec::with_capacity(sessions.len());
    for session in sessions {
        if session.id != root
            && (session.project_id != project || !collaboration::attached_member(c, &session)?)
        {
            continue;
        }
        let owner = owners
            .get(&session.id)
            .ok_or(AppError::StorageUnavailable)?;
        let stopping = flags.is_stopping(&session);
        rows.push(owner.text_summary(c, session, stopping)?);
    }
    Ok(rows)
}
