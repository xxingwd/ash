//! Durable scheduling authority. The Runtime owns wakeups, never permission.
use super::{db, id, query, LiveControl, Result, Store};
use ash_core::{AppError, SessionId};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::collections::HashMap;
use tokio::sync::{oneshot, Semaphore};

/// Wait for Runtime quiescence without ordering the wait behind business commands.
pub(crate) struct DrainWaits {
    slots: Semaphore,
    pending: parking_lot::Mutex<HashMap<SessionId, Vec<crate::runtime::Reply<()>>>>,
}
impl Default for DrainWaits {
    fn default() -> Self {
        Self {
            slots: Semaphore::new(128),
            pending: Default::default(),
        }
    }
}
impl DrainWaits {
    pub(crate) fn take(&self) -> HashMap<SessionId, Vec<crate::runtime::Reply<()>>> {
        std::mem::take(&mut *self.pending.lock())
    }
    pub(crate) fn restore(&self, root: SessionId, replies: Vec<crate::runtime::Reply<()>>) {
        self.pending.lock().entry(root).or_default().extend(replies);
    }
}

// Coalesced invalidations, never submission payloads or claim authority.
#[derive(Default)]
pub(crate) struct InputChanges {
    pub ready: tokio::sync::Notify,
    pub schedules: tokio::sync::Notify,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DispatchState {
    Idle,
    Paused,
    Queued,
    Resume,
}
impl DispatchState {
    pub(crate) fn is_enabled(self) -> bool {
        matches!(self, Self::Queued | Self::Resume)
    }
    pub(crate) fn is_paused(self) -> bool {
        self == Self::Paused
    }
    fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Paused => "paused",
            Self::Queued => "queued",
            Self::Resume => "resume",
        }
    }
}

pub(super) fn state(c: &Connection, session: SessionId) -> Result<DispatchState> {
    let value: String = c
        .query_row(
            "SELECT dispatch_state FROM sessions WHERE id=?1",
            [session.to_string()],
            |r| r.get(0),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    match value.as_str() {
        "idle" => Ok(DispatchState::Idle),
        "paused" => Ok(DispatchState::Paused),
        "queued" => Ok(DispatchState::Queued),
        "resume" => Ok(DispatchState::Resume),
        _ => Err(db(format!("unknown dispatch state: {value}"))),
    }
}
pub(super) fn set(c: &Connection, session: SessionId, value: DispatchState) -> Result<bool> {
    // Distinguish an unchanged session from a missing one without changing revision.
    let mut previous = state(c, session)?;
    update(c, session, &mut previous, value)
}

pub(super) fn update(
    c: &Connection,
    session: SessionId,
    current: &mut DispatchState,
    value: DispatchState,
) -> Result<bool> {
    if *current == value {
        return Ok(false);
    }
    c.execute(
        "UPDATE sessions SET dispatch_state=?2 WHERE id=?1",
        params![session.to_string(), value.as_str()],
    )
    .map_err(db)?;
    *current = value;
    Ok(true)
}

pub(super) fn queue(
    tx: &Transaction<'_>,
    session: SessionId,
    current: &mut DispatchState,
) -> Result<()> {
    update(tx, session, current, DispatchState::Queued).map(drop)
}

pub(super) fn stop_roots(c: &Connection, root: SessionId) -> Result<Vec<SessionId>> {
    let mut scopes = query(
        c,
        "SELECT session_id FROM bot_threads WHERE owner_id=?1",
        [root.to_string()],
        |row| id(row, "session_id"),
    )?;
    scopes.push(root);
    Ok(scopes)
}

pub(super) fn disable_stopped_bot(tx: &Transaction<'_>, root: SessionId) -> Result<()> {
    let changed = tx
        .execute(
            "UPDATE bots SET enabled=0 WHERE session_id=?1 AND enabled=1",
            [root.to_string()],
        )
        .map_err(db)?;
    if changed != 0 {
        tx.execute(
            "UPDATE sessions SET revision=revision+1 WHERE id=?1",
            [root.to_string()],
        )
        .map_err(db)?;
    }
    Ok(())
}

impl Store {
    pub(crate) async fn wait_for_drain(&self, root: SessionId) -> Result<()> {
        let _slot = self
            .drain_waits
            .slots
            .try_acquire()
            .map_err(|_| AppError::Overloaded)?;
        let (reply, receive) = oneshot::channel();
        {
            let flags = self.control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            let mut pending = self.drain_waits.pending.lock();
            // Cancelled callers release their slots without cancelling work.
            pending.retain(|_, replies| {
                replies.retain(|reply| !reply.is_closed());
                !replies.is_empty()
            });
            pending.entry(root).or_default().push(reply);
            self.input_changes.ready.notify_one();
        }
        receive.await.map_err(|_| AppError::StorageUnavailable)?
    }
    pub(crate) async fn drain_pending(&self, root: SessionId) -> Result<bool> {
        let store = self.clone();
        self.writer_call(move |c, owners| {
            let route = owners.route();
            let sessions = owners.sessions()?;
            let flags = store.control.read();
            super::session_controls::drain_pending(c, sessions, &flags, root, route.as_deref())
        })
        .await
    }
    pub(super) fn track_committed_stop(
        &self,
        flags: &mut LiveControl,
        root: SessionId,
        scopes: impl IntoIterator<Item = SessionId>,
    ) -> ash_core::CancellationToken {
        for scope in scopes {
            flags.scopes.insert(scope);
            flags.pending_stops.insert(scope);
        }
        let settled = flags.stop_settled.entry(root).or_default().settled.clone();
        self.input_changes.ready.notify_one();
        self.input_changes.schedules.notify_one();
        settled
    }
    pub(crate) async fn stop_root_dispatch(
        &self,
        root: SessionId,
    ) -> Result<ash_core::CancellationToken> {
        let store = self.clone();
        self.writer_call(move |c, owners| {
            let mut flags = store.control.write();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            let scopes = super::session_controls::stop_root(c, owners.sessions()?, root)?;
            Ok(store.track_committed_stop(&mut flags, root, scopes))
        })
        .await
    }
}

#[cfg(test)]
impl Store {
    pub(crate) async fn dispatch_state(&self, session: SessionId) -> Result<DispatchState> {
        self.call(move |c| state(c, session)).await
    }
}
