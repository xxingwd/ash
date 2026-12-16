//! Durable control facts for the active session owners. The Runtime owns waits
//! and cancellation; the writer owns membership, grants and publication.

use super::{commit_staged, db, dispatch, id, query, LiveControl, Result, Store};
use crate::session::START_INPUTS;
use ash_core::{AppError, AshError, SessionId};
use rusqlite::{Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};

use super::startup::Sessions as Owners;

fn require_root(c: &Connection, root: SessionId) -> Result<()> {
    let is_root = c
        .query_row(
            "SELECT parent_id IS NULL AND root_id=id FROM sessions WHERE id=?1",
            [root.to_string()],
            |row| row.get::<_, bool>(0),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    if !is_root {
        return Err(AppError::Forbidden.into());
    }
    Ok(())
}

pub(super) fn members(c: &Connection, roots: &[SessionId]) -> Result<HashMap<SessionId, bool>> {
    let mut members = HashMap::new();
    for root in roots {
        require_root(c, *root)?;
        let entries = query(
            c,
            "SELECT id, execution_id IS NOT NULL AS active FROM sessions WHERE root_id=?1",
            [root.to_string()],
            |row| Ok((id::<SessionId>(row, "id")?, row.get::<_, bool>("active")?)),
        )?;
        members.extend(entries);
    }
    Ok(members)
}

pub(super) fn load_members(
    c: &Connection,
    owners: &mut Owners,
    ids: impl IntoIterator<Item = SessionId>,
) -> Result<()> {
    for id in ids {
        owners.load_id(c, id)?.publication.check_valid()?;
    }
    Ok(())
}

pub(super) fn stop_root(
    c: &mut Connection,
    owners: &mut Owners,
    root: SessionId,
) -> Result<Vec<SessionId>> {
    let tx = c.transaction().map_err(db)?;
    require_root(&tx, root)?;
    let roots = dispatch::stop_roots(&tx, root)?;
    let ids: HashSet<_> = members(&tx, &roots)?.into_keys().collect();
    load_members(&tx, owners, ids.iter().copied())?;
    let staged = (|| {
        dispatch::disable_stopped_bot(&tx, root)?;
        owners
            .active
            .iter()
            .filter(|(id, _)| ids.contains(id))
            .map(|(id, owner)| Ok((*id, owner.stage_pause(&tx)?)))
            .collect::<Result<HashMap<_, _>>>()
    })();
    match commit_staged(tx, staged) {
        Ok(mut plans) => {
            for (id, owner) in owners.active.iter_mut().filter(|(id, _)| ids.contains(id)) {
                if let Some(Some(plan)) = plans.remove(id) {
                    owner.publication.publish(plan);
                }
            }
            Ok(roots)
        }
        Err(error) => {
            if matches!(error, AshError::App(AppError::OutcomeUnknown)) {
                for (id, owner) in owners.active.iter_mut() {
                    if ids.contains(id) {
                        owner.publication.invalidate();
                    }
                }
            }
            Err(error)
        }
    }
}

pub(super) fn drain_pending(
    c: &Connection,
    owners: &Owners,
    flags: &LiveControl,
    root: SessionId,
    route: Option<&str>,
) -> Result<bool> {
    let members = members(c, &[root])?;
    for id in members.keys() {
        if let Some(owner) = owners.active.get(id) {
            owner.publication.check_valid()?;
        }
    }
    if flags.scopes.contains(&root)
        || members
            .iter()
            .any(|(id, active)| *active || flags.scopes.contains(id))
    {
        return Ok(true);
    }
    // An idle passive queue is not workload. Only the selected branch and
    // the same grant that would admit a new execution can keep Drain pending.
    let queued = query(
        c,
        &format!("SELECT DISTINCT s.id {START_INPUTS} AND s.root_id=?1"),
        [root.to_string()],
        |row| id::<SessionId>(row, "id"),
    )?;
    let Some(route) = route else {
        return Ok(!queued.is_empty());
    };
    for id in queued {
        if super::session_access::eligible(c, &super::get_session(c, id)?, route)? {
            return Ok(true);
        }
    }
    Ok(false)
}

impl Store {
    pub(crate) async fn resume_root(
        &self,
        root: SessionId,
        route: std::sync::Arc<str>,
    ) -> Result<()> {
        let control = self.control.clone();
        let wake = self.input_changes.clone();
        self.writer_call(move |c, registry| {
            let flags = control.read();
            let owners = registry.sessions()?;
            let tx = c.transaction().map_err(db)?;
            require_root(&tx, root)?;
            let parent = super::get_session(&tx, root)?;
            if !super::session_access::allowed(&tx, &parent)? {
                return Err(AppError::Forbidden.into());
            }
            let ids = members(&tx, &[root])?;
            load_members(&tx, owners, ids.keys().copied())?;
            let staged = (|| {
                let mut plans = Vec::new();
                for id in std::iter::once(root).chain(ids.keys().copied().filter(|id| *id != root))
                {
                    let session = super::get_session(&tx, id)?;
                    if flags.is_stopping(&session) {
                        return Err(AppError::Busy.into());
                    }
                    if id != root && !super::collaboration::eligible_member(&tx, &session, &route)?
                    {
                        continue;
                    }
                    if let Some(plan) = owners.active[&id].stage_resume(&tx)? {
                        plans.push((id, plan));
                    }
                }
                Ok(plans)
            })();
            let plans = commit_staged(tx, staged).inspect_err(|error| {
                if matches!(error, AshError::App(AppError::OutcomeUnknown)) {
                    for id in ids.keys() {
                        if let Some(owner) = owners.active.get_mut(id) {
                            owner.publication.invalidate();
                        }
                    }
                }
            })?;
            for (id, plan) in plans {
                if let Some(owner) = owners.active.get_mut(&id) {
                    owner.publication.publish(plan);
                }
            }
            wake.ready.notify_one();
            wake.schedules.notify_one();
            Ok(())
        })
        .await
    }

    pub(crate) async fn stop_members(&self, root: SessionId) -> Result<(Vec<SessionId>, bool)> {
        self.writer_call(move |c, owners| {
            let sessions = owners.sessions()?;
            require_root(c, root)?;
            let roots = dispatch::stop_roots(c, root)?;
            let members = members(c, &roots)?;
            for id in members.keys() {
                if let Some(owner) = sessions.active.get(id) {
                    owner.publication.check_valid()?;
                }
            }
            let active = members.values().any(|v| *v);
            Ok((members.into_keys().collect(), active))
        })
        .await
    }
}
