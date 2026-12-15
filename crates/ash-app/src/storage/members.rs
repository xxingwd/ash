//! Full same-root member summaries, refreshed at a committed writer cut.
use super::{collaboration, get_session, id, query, session_access, LiveControl, Result};
use crate::{session::SessionOwner, session_publication::SessionSummary};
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
    let ids = query(
        c,
        "SELECT id FROM sessions WHERE root_id=?1 ORDER BY created_at,id",
        [root.to_string()],
        |r| id(r, "id"),
    )?;
    if ids.len() <= 1 {
        if let Some(owner) = owners.get_mut(&root) {
            if owner.publication.stage_members(Arc::from([])) {
                detail.insert(root);
            }
        }
        return Ok(());
    }
    let rows = read(c, owners, &ids, route, flags).inspect_err(|_| {
        for id in &ids {
            if let Some(owner) = owners.get_mut(id) {
                owner.publication.invalidate();
            }
        }
    })?;
    for id in ids {
        if let Some(owner) = owners.get_mut(&id) {
            let members = if rows.iter().any(|row| row.session.id == id) {
                rows.iter()
                    .filter(|row| row.session.id != id)
                    .cloned()
                    .collect()
            } else {
                Arc::from([])
            };
            if owner.publication.stage_members(members) {
                detail.insert(id);
            }
        }
    }
    Ok(())
}

fn read(
    c: &Connection,
    owners: &HashMap<SessionId, SessionOwner>,
    ids: &[SessionId],
    route: &str,
    flags: &LiveControl,
) -> Result<Vec<Arc<SessionSummary>>> {
    let mut rows = Vec::new();
    for &id in ids {
        let session = get_session(c, id)?;
        let visible = if session.parent_id.is_none() {
            session_access::allows_input(c, &session, route, false)?
        } else {
            collaboration::visible_member(c, &session, route)?
        };
        if visible {
            let stopping = flags.is_stopping(&session);
            rows.push(
                owners
                    .get(&id)
                    .ok_or(AppError::StorageUnavailable)?
                    .text_summary(c, session, stopping)?,
            );
        }
    }
    Ok(rows)
}
