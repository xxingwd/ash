//! Member projections exist only while someone is watching the group.
use super::{
    collaboration, db, get_session,
    session::summary::{self, FIELDS},
    LiveControl, Result, SESSION_FIELDS,
};
use crate::{session::SessionOwner, session_publication::SessionSummary};
use ash_core::{ProjectId, SessionId};
use rusqlite::Connection;
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

type Sessions = HashMap<SessionId, SessionOwner>;

pub(super) fn read(
    c: &Connection,
    owners: &Sessions,
    root: SessionId,
    project: ProjectId,
    flags: &LiveControl,
) -> Result<Vec<Arc<SessionSummary>>> {
    let mut stmt=c.prepare_cached(&format!("SELECT {SESSION_FIELDS}, {FIELDS}, imported.child_id IS NOT NULL AS imported
        FROM sessions s JOIN branches b ON b.id=s.selected_branch_id AND b.session_id=s.id
        LEFT JOIN imported_agent_creations imported ON imported.child_id=s.id AND imported.parent_id=?1
        WHERE s.root_id=?1 AND s.project_id=?2 AND NOT s.archived
        AND NOT EXISTS(SELECT 1 FROM bot_threads WHERE owner_id=?1)
        AND (s.id=?1 OR NOT EXISTS(SELECT 1 FROM bots WHERE session_id=s.id))
        ORDER BY s.created_at,s.id")).map_err(db)?;
    let mut query = stmt
        .query([root.to_string(), project.to_string()])
        .map_err(db)?;
    let mut group = Vec::new();
    while let Some(row) = query.next().map_err(db)? {
        if let Some(summary) = summary::member(row, owners, flags)? {
            group.push(summary);
        }
    }
    Ok(group)
}

pub(super) fn refresh(
    c: &Connection,
    owners: &mut Sessions,
    root: SessionId,
    route: &str,
    flags: &LiveControl,
    detail: &mut BTreeSet<SessionId>,
) -> Result<()> {
    let watching: Vec<_> = owners
        .iter()
        .filter_map(|(&id, owner)| (owner.publication.observed_root() == Some(root)).then_some(id))
        .collect();
    if watching.is_empty() {
        return Ok(());
    }
    let group = (|| {
        let parent = get_session(c, root)?;
        if !collaboration::allows_managed_root(c, &parent, route, false)? {
            return Ok(Vec::new());
        }
        read(c, owners, root, parent.project_id, flags)
    })()
    .inspect_err(|_| {
        for id in &watching {
            if let Some(owner) = owners.get_mut(id) {
                owner.publication.invalidate();
            }
        }
    })?;
    for id in watching {
        if let Some(owner) = owners.get_mut(&id) {
            if owner.publication.stage_members(&group) {
                detail.insert(id);
            }
        }
    }
    Ok(())
}
