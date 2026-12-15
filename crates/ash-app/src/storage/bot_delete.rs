//! Delete a settled Bot Web root and its direct managed children. Stop is separate.
use super::{
    catalog, collaboration, db,
    dispatch::{self, DispatchState},
    get_session, query, session_access, session_controls,
    startup::commit_staged,
    workspaces, Result, Store,
};
use ash_core::{AppError, AshError, SessionId};
use rusqlite::{params, OptionalExtension, Transaction};
use uuid::Uuid;

fn retire_bot(tx: &Transaction<'_>, root: SessionId, members: &[SessionId]) -> Result<()> {
    let root_id = root.to_string();
    tx.execute(
        "DELETE FROM bot_allowed_projects WHERE bot_id=?1",
        [&root_id],
    )
    .map_err(db)?;
    // Cascade the Bot's schedule ledger and detach its preserved workspace marker.
    tx.execute("DELETE FROM bots WHERE session_id=?1", [&root_id])
        .map_err(db)?;
    super::session_retirement::retire_history_tree(tx, root, members)
}

impl Store {
    /// Requires a disabled, paused root with all Runtime work retired; a
    /// rejected request neither pauses the Bot nor removes any part of it.
    /// A repeated delete returns NotFound; the tombstone prevents ID reuse.
    pub(crate) async fn delete_bot(&self, id: SessionId, expected_revision: u64) -> Result<()> {
        let store = self.clone();
        self.writer_call(move |c, owners| {
            let flags = store.control.read();
            if flags.shutdown { return Err(AppError::StorageUnavailable.into()); }
            let catalog = owners.catalog()?;
            let owners = owners.sessions()?;
            let tx = c.transaction().map_err(db)?;
            let mut affected = vec![id];
            let staged = (|| {
                let key = id.to_string();
                let enabled: bool = tx.query_row("SELECT enabled FROM bots WHERE session_id=?1", [&key], |r| r.get(0))
                    .optional().map_err(db)?.ok_or(AppError::NotFound)?;
                let session = get_session(&tx, id)?;
                if session.revision != expected_revision { return Err(AppError::Conflict.into()); }
                let unsupported: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM bot_threads WHERE session_id=?1 OR owner_id=?1)
                    OR EXISTS(SELECT 1 FROM bots b JOIN sessions s ON s.id=b.session_id WHERE s.root_id=?1 AND s.id<>?1)
                    OR NOT EXISTS(SELECT 1 FROM bot_workspaces WHERE bot_id=?1 AND project_id=?2)",
                    params![key, session.project_id.to_string()], |r| r.get(0)).map_err(db)?;
                if unsupported || session.parent_id.is_some() || session.root_id != id
                    || workspaces::project_in(&tx, id)? != session.project_id
                    || !collaboration::managed_root(&tx, id)? {
                    return Err(AppError::Forbidden.into());
                }
                let members = session_controls::members(&tx, &[id])?;
                affected.extend(members.keys().copied().filter(|member| *member != id));
                if enabled { return Err(AppError::Busy.into()); }
                for (&member, &executing) in &members {
                    let current = if member == id { session.clone() } else { get_session(&tx, member)? };
                    let owner = owners.get(&member).ok_or(AppError::StorageUnavailable)?;
                    owner.check_scope(session_access::scope(&current))?;
                    owner.publication.check_valid()?;
                    if executing || flags.is_stopping(&current)
                        || dispatch::state(&tx, member)? != DispatchState::Paused
                        || owner.publication.has_running_tasks() {
                        return Err(AppError::Busy.into());
                    }
                }
                let unfinished: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM bot_schedule_runs r JOIN bot_schedules s ON s.id=r.schedule_id
                    WHERE s.bot_id=?1 AND r.finished_at IS NULL)", [&key], |r| r.get(0)).map_err(db)?;
                let schedule_ids: Vec<Uuid> = query(&tx, "SELECT id FROM bot_schedules WHERE bot_id=?1", [&key], |r| super::id(r, "id"))?;
                // A finished ledger row does not prove the process owner has
                // retired yet. No new claim can pass the held writer/control cut.
                if unfinished || {
                    let active = store.schedule_tokens.lock();
                    schedule_ids.iter().any(|schedule| active.contains_key(schedule))
                } {
                    return Err(AppError::Busy.into());
                }
                let prior = {
                    let publication = catalog.lock();
                    publication.check_valid()?;
                    publication.prior_rows()
                };
                retire_bot(&tx, id, &affected)?;
                catalog::cut(&tx, &prior)
            })();
            match commit_staged(tx, staged) {
                Ok(cut) => {
                    for id in affected {
                        if let Some(mut owner) = owners.remove(&id) {
                            owner.publication.deleted();
                        }
                    }
                    catalog.lock().reconcile(cut);
                    catalog.lock().bots_updated();
                    Ok(())
                }
                Err(error) => {
                    if matches!(error, AshError::App(AppError::OutcomeUnknown)) {
                        for id in affected {
                            if let Some(owner) = owners.get_mut(&id) {
                                owner.publication.invalidate();
                            }
                        }
                        catalog.lock().invalidate();
                    }
                    Err(error)
                }
            }
        }).await
    }
}

#[cfg(test)]
#[path = "bot_delete_tests.rs"]
mod tests;
