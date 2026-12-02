//! Durable scheduling authority. The Runtime owns wakeups, never permission.
use super::{bots, db, get_session, id, query, transactions, LiveControl, Result, Store};
use ash_core::{AppError, InputMode, Item, MessageSource, ProjectId, SessionId, Turn};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::{collections::HashMap, sync::Arc};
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
    targets: parking_lot::Mutex<std::collections::HashMap<SessionId, bool>>,
    pub(crate) ready: tokio::sync::Notify,
    archived: parking_lot::Mutex<
        std::collections::HashMap<ProjectId, std::collections::HashSet<SessionId>>,
    >,
    sessions: parking_lot::Mutex<std::collections::HashMap<SessionId, bool>>,
    projects: parking_lot::Mutex<std::collections::HashSet<ProjectId>>,
    projects_dirty: std::sync::atomic::AtomicBool,
}
impl InputChanges {
    pub(crate) fn notify_archived(
        &self,
        project: ProjectId,
        roots: std::collections::HashSet<SessionId>,
    ) {
        self.archived
            .lock()
            .entry(project)
            .or_default()
            .extend(roots);
        self.ready.notify_one();
    }
    pub(crate) fn take_archived(
        &self,
    ) -> std::collections::HashMap<ProjectId, std::collections::HashSet<SessionId>> {
        std::mem::take(&mut *self.archived.lock())
    }
    pub(crate) fn notify_session(&self, id: SessionId) {
        self.sessions.lock().entry(id).or_default();
        self.ready.notify_one();
    }
    pub(crate) fn notify_copy(&self, id: SessionId) {
        self.sessions.lock().insert(id, true);
        self.ready.notify_one();
    }
    pub(crate) fn take_changed_sessions(&self) -> std::collections::HashMap<SessionId, bool> {
        std::mem::take(&mut *self.sessions.lock())
    }
    pub(crate) fn notify_projects(&self) {
        self.projects_dirty
            .store(true, std::sync::atomic::Ordering::Release);
        self.ready.notify_one();
    }
    pub(crate) fn notify_project(&self, id: ProjectId) {
        self.projects.lock().insert(id);
        self.notify_projects();
    }
    pub(crate) fn take_changed_projects(&self) -> std::collections::HashSet<ProjectId> {
        std::mem::take(&mut *self.projects.lock())
    }
    pub(crate) fn take_projects(&self) -> bool {
        self.projects_dirty
            .swap(false, std::sync::atomic::Ordering::AcqRel)
    }
    pub(crate) fn take(&self) -> std::collections::HashMap<SessionId, bool> {
        std::mem::take(&mut *self.targets.lock())
    }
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
    let previous = state(c, session)?;
    if previous == value {
        return Ok(false);
    }
    c.execute(
        "UPDATE sessions SET dispatch_state=?2 WHERE id=?1",
        params![session.to_string(), value.as_str()],
    )
    .map_err(db)?;
    Ok(true)
}

/// Called only after a new immutable input has been inserted.
pub(super) fn ingress(
    tx: &Transaction<'_>,
    session: SessionId,
    source: &MessageSource,
    mode: InputMode,
) -> Result<()> {
    let explicit = matches!(
        (source, mode),
        (MessageSource::User, InputMode::Followup | InputMode::Steer)
            | (MessageSource::Agent { .. }, InputMode::Followup)
    );
    let automatic = matches!(
        (source, mode),
        (MessageSource::Channel { .. }, _)
            | (
                MessageSource::AgentFinished { .. } | MessageSource::ScheduledTask { .. },
                InputMode::Followup
            )
    );
    let current = state(tx, session)?;
    if (explicit && current != DispatchState::Resume)
        || (automatic
            && current == DispatchState::Idle
            && bots::bot_enabled(tx, session)? == Some(true))
    {
        set(tx, session, DispatchState::Queued)?;
    }
    Ok(())
}

pub(super) fn reset_boot(tx: &Transaction<'_>) -> Result<()> {
    tx.execute(
        "UPDATE sessions SET dispatch_state='idle' WHERE dispatch_state<>'idle'",
        [],
    )
    .map_err(db)?;
    let sql = format!("UPDATE sessions SET dispatch_state='queued' WHERE dispatch_state='idle' AND archived=0 AND EXISTS(SELECT 1 FROM bots b LEFT JOIN bot_threads thread ON thread.session_id=b.session_id LEFT JOIN bots owner ON owner.session_id=thread.owner_id WHERE b.session_id=sessions.id AND b.enabled=1 AND COALESCE(owner.enabled,1)=1) AND EXISTS(SELECT 1 FROM turns t JOIN items i ON i.id=t.first_item_id WHERE t.branch_id=sessions.selected_branch_id AND t.state_kind='pending' AND {})", transactions::eligible_input("0"));
    tx.execute(&sql, []).map_err(db)?;
    Ok(())
}

pub(super) fn pause_scope(tx: &Transaction<'_>, owner: &crate::Session) -> Result<()> {
    if owner.parent_id.is_none() {
        tx.execute(
            "UPDATE sessions SET dispatch_state='paused' WHERE root_id=?1",
            [owner.id.to_string()],
        )
        .map_err(db)?;
    } else {
        set(tx, owner.id, DispatchState::Paused)?;
    }
    Ok(())
}

/// Persist the pause before handing any active-work cancellation to Runtime.
pub(super) fn stop_root_in(tx: &Transaction<'_>, owner: &crate::Session) -> Result<Vec<SessionId>> {
    let root = owner.id;
    if owner.parent_id.is_some() {
        return Err(AppError::Forbidden.into());
    }
    let mut scopes = query(
        tx,
        "SELECT session_id FROM bot_threads WHERE owner_id=?1",
        [root.to_string()],
        |row| id(row, "session_id"),
    )?;
    scopes.push(root);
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
    for scope in &scopes {
        tx.execute(
            "UPDATE sessions SET dispatch_state='paused' WHERE root_id=?1",
            [scope.to_string()],
        )
        .map_err(db)?;
    }
    Ok(scopes)
}

pub(super) fn resume_root_in(
    tx: &Transaction<'_>,
    flags: &LiveControl,
    owner: &crate::Session,
) -> Result<Vec<SessionId>> {
    let root = owner.id;
    if owner.parent_id.is_some() {
        return Err(AppError::Forbidden.into());
    }
    if let Some(parent) = bots::bot_thread_owner(tx, root)? {
        if bots::bot_enabled(tx, parent)? != Some(true) {
            return Err(AppError::Forbidden.into());
        }
    }
    let sessions: Vec<SessionId> = query(
        tx,
        "SELECT id FROM sessions WHERE root_id=?1 OR root_id IN (SELECT session_id FROM bot_threads WHERE owner_id=?1) ORDER BY id",
        [root.to_string()],
        |r| id(r, "id"),
    )?;
    for session in &sessions {
        let target = get_session(tx, *session)?;
        if flags.is_stopping(&target) {
            return Err(AppError::Busy.into());
        }
        let changed = tx
            .execute(
                "UPDATE bots SET enabled=1 WHERE session_id=?1 AND enabled=0",
                [session.to_string()],
            )
            .map_err(db)?;
        if changed != 0 {
            tx.execute(
                "UPDATE sessions SET revision=revision+1 WHERE id=?1",
                [session.to_string()],
            )
            .map_err(db)?;
        }
        let state = if !target.archived
            && !super::get_project(tx, target.project_id)?.archived
            && super::queued_count(tx, *session)? > 0
        {
            DispatchState::Resume
        } else {
            DispatchState::Idle
        };
        set(tx, *session, state)?;
    }
    Ok(sessions)
}

pub(crate) struct DispatchClaim {
    pub session: crate::Session,
    pub input: Arc<Item>,
    pub turn: Turn,
    pub workspace: crate::Project,
    pub is_bot: bool,
    pub models: Arc<crate::Models>,
}

impl Store {
    /// Decide permission, resolve the execution environment and admit in one writer transaction.
    pub(crate) async fn claim_session(
        &self,
        session: SessionId,
        catalog: crate::models::SharedCatalog,
    ) -> Result<Option<DispatchClaim>> {
        let control = self.control.clone();
        let changes = self.input_changes.clone();
        self.call(move |c| {
            let flags = control.read();
            let tx = c.transaction().map_err(db)?;
            let owner = match get_session(&tx, session) {
                Ok(owner) => owner,
                Err(ash_core::AshError::App(AppError::NotFound)) => return Ok(None),
                Err(error) => return Err(error),
            };
            if flags.is_stopping(&owner) {
                return Ok(None);
            }
            let permission = match state(&tx, session)? {
                DispatchState::Idle | DispatchState::Paused => return Ok(None),
                DispatchState::Queued => transactions::Admission::Queued,
                DispatchState::Resume => transactions::Admission::Resume,
            };
            if owner.archived || super::get_project(&tx, owner.project_id)?.archived {
                set(&tx, session, DispatchState::Idle)?;
                tx.commit().map_err(db)?;
                changes.notify_session(session);
                return Ok(None);
            }
            let bot = bots::bot_enabled(&tx, session)?;
            let workspace = super::workspaces::workspace_in(&tx, session)?;
            if bot == Some(false) || !bots::workspace_allowed(&tx, owner.root_id, workspace.id)? {
                set(&tx, session, DispatchState::Paused)?;
                tx.commit().map_err(db)?;
                changes.notify_session(session);
                return Ok(None);
            }
            let active: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM turns WHERE session_id=?1 AND state_kind='running')",
                [session.to_string()], |row| row.get(0),
            ).map_err(db)?;
            if active {
                return Ok(None);
            }
            // Resolve against the old branch head. If there is no admissible input,
            // discard the model update while retaining the eligibility transition.
            tx.execute_batch("SAVEPOINT dispatch_model").map_err(db)?;
            let (resolved, models) =
                super::resolve_session_model_in(&tx, owner, bot.is_some(), &catalog)?;
            let Some(turn) = transactions::admit_in(
                &tx,
                resolved.selected_branch_id,
                permission,
                &super::now(),
            )?
            else {
                tx.execute_batch("ROLLBACK TO dispatch_model; RELEASE dispatch_model")
                    .map_err(db)?;
                set(&tx, session, DispatchState::Idle)?;
                tx.commit().map_err(db)?;
                changes.notify_session(session);
                return Ok(None);
            };
            tx.execute_batch("RELEASE dispatch_model").map_err(db)?;
            let input = transactions::items(&tx, turn.id)?
                .into_iter()
                .next()
                .ok_or(AppError::Conflict)?;
            let session = get_session(&tx, session)?;
            set(&tx, session.id, DispatchState::Queued)?;
            tx.commit().map_err(db)?;
            Ok(Some(DispatchClaim {
                session,
                input: Arc::new(input),
                turn,
                workspace,
                is_bot: bot.is_some(),
                models,
            }))
        })
        .await
    }

    pub(crate) fn notify_input(&self, id: SessionId, history_changed: bool) {
        let mut targets = self.input_changes.targets.lock();
        *targets.entry(id).or_default() |= history_changed;
        self.input_changes.ready.notify_one();
    }

    pub(crate) async fn dispatch_state(&self, session: SessionId) -> Result<DispatchState> {
        self.call(move |c| state(c, session)).await
    }
    #[cfg(test)]
    pub(crate) async fn set_dispatch_state(
        &self,
        session: SessionId,
        value: DispatchState,
    ) -> Result<bool> {
        self.call(move |c| set(c, session, value)).await
    }
    pub(crate) async fn dispatch_candidates(&self) -> Result<Vec<SessionId>> {
        self.call(|c| {
            let sql = format!("SELECT s.id FROM sessions s WHERE s.dispatch_state IN ('queued','resume') ORDER BY COALESCE((SELECT min(t.created_at) FROM turns t JOIN items i ON i.id=t.first_item_id AND i.turn_id=t.id WHERE t.branch_id=s.selected_branch_id AND t.state_kind='pending' AND {}),s.updated_at),s.id", transactions::eligible_input("s.dispatch_state='resume'"));
            query(c, &sql, [], |r| id(r, "id"))
        }).await
    }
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
        self.call(move |c| {
            if get_session(c, root)?.parent_id.is_some() {
                return Err(AppError::Forbidden.into());
            }
            let flags = store.control.read();
            if store.goal_drivers.lock().armed(root) {
                return Ok(true);
            }
            for id in &flags.branches {
                if get_session(c, *id)?.root_id == root {
                    return Ok(true);
                }
            }
            c.query_row("SELECT EXISTS(SELECT 1 FROM sessions s WHERE s.root_id=?1 AND (s.dispatch_state IN ('queued','resume') OR EXISTS(SELECT 1 FROM turns t WHERE t.session_id=s.id AND t.state_kind='running')))", [root.to_string()], |row| row.get(0)).map_err(db)
        }).await
    }
    #[cfg(test)]
    pub(crate) async fn claim_dispatch(
        &self,
        branch: ash_core::BranchId,
        model: Option<ash_core::ModelId>,
    ) -> Result<Option<(Arc<Item>, Turn)>> {
        let owner = self
            .call(move |c| {
                let branch = transactions::get_branch(c, branch)?;
                get_session(c, branch.session_id)
            })
            .await?;
        if owner.selected_branch_id != branch
            || model.is_some_and(|model| model != owner.config.model)
        {
            return Ok(None);
        }
        let models = crate::Models::from_config(serde_json::from_value(serde_json::json!({
            "providers": {"p": {"models": {"m": {"protocol":"openai", "context_window":200000}}}}
        })).map_err(db)?).map_err(db)?;
        let catalog = Arc::new(parking_lot::RwLock::new(crate::models::Catalog {
            selected: "p/m".into(),
            models: Arc::new(models),
        }));
        Ok(self
            .claim_session(owner.id, catalog)
            .await?
            .map(|claim| (claim.input, claim.turn)))
    }
    pub(crate) async fn pause_dispatch_scope(&self, root: SessionId) -> Result<()> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let owner = get_session(&tx, root)?;
            pause_scope(&tx, &owner)?;
            tx.commit().map_err(db)
        })
        .await
    }
    pub(super) fn track_committed_stop(
        &self,
        flags: &mut LiveControl,
        root: SessionId,
        scopes: impl IntoIterator<Item = SessionId>,
    ) -> ash_core::CancellationToken {
        let mut goals = self.goal_drivers.lock();
        for scope in scopes {
            goals.disarm(scope, crate::GoalDisarmReason::Stop);
            flags.scopes.insert(scope);
            flags.pending_stops.insert(scope);
        }
        let settled = flags.stop_settled.entry(root).or_default().settled.clone();
        self.input_changes.ready.notify_one();
        settled
    }
    pub(crate) async fn stop_root_dispatch(
        &self,
        root: SessionId,
    ) -> Result<ash_core::CancellationToken> {
        let store = self.clone();
        self.call(move |c| {
            let mut flags = store.control.write();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            let tx = c.transaction().map_err(db)?;
            let owner = get_session(&tx, root)?;
            let scopes = stop_root_in(&tx, &owner)?;
            tx.commit().map_err(db)?;
            Ok(store.track_committed_stop(&mut flags, root, scopes))
        })
        .await
    }
    pub(crate) async fn resume_dispatch_scope(&self, root: SessionId) -> Result<Vec<SessionId>> {
        let store = self.clone();
        self.call(move |c| {
            let flags = store.control.read();
            let tx = c.transaction().map_err(db)?;
            let owner = get_session(&tx, root)?;
            let sessions = resume_root_in(&tx, &flags, &owner)?;
            tx.commit().map_err(db)?;
            for id in &sessions {
                store.notify_input(*id, false);
            }
            Ok(sessions)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn merged_queue_changes_preserve_history_invalidation() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let session = SessionId::new();
        for history_flags in [[true, false], [false, true]] {
            for history_changed in history_flags {
                store.notify_input(session, history_changed);
            }
            assert_eq!(store.input_changes.take().remove(&session), Some(true));
        }
        store.close().await.unwrap();
    }

    use super::*;
    use ash_core::{BranchId, ItemId, TurnResult, Usage};

    #[tokio::test]
    async fn archive_revokes_dispatch_without_erasing_accepted_input() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        for archive_project in [false, true] {
            let path = dir.path().join(if archive_project {
                "project"
            } else {
                "session"
            });
            std::fs::create_dir(&path).unwrap();
            let id = crate::tests::store_root(&store, &path).await;
            let session = store.session(id).await.unwrap();
            let branch = session.selected_branch_id;
            let input = ItemId::new();
            store
                .send_mode(
                    branch,
                    input,
                    "pending".into(),
                    None,
                    None,
                    InputMode::Followup,
                )
                .await
                .unwrap();
            assert!(store.drain_pending(id).await.unwrap());
            if archive_project {
                store
                    .update_project(session.project_id, None, true, None)
                    .await
                    .unwrap();
            } else {
                let revision = store.session(id).await.unwrap().revision;
                store
                    .set_session_archived(id, true, revision)
                    .await
                    .unwrap();
            }
            assert!(!store.drain_pending(id).await.unwrap());
            assert!(store.claim_dispatch(branch, None).await.unwrap().is_none());
            assert_eq!(store.inbox(branch).await.unwrap()[0].id, input);
        }
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn compaction_cannot_claim_ahead_of_accepted_input() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let id = crate::tests::store_root(&store, dir.path()).await;
        let branch = store.session(id).await.unwrap().selected_branch_id;
        assert_eq!(store.queued_count(id).await.unwrap(), 0);
        let input = ItemId::new();
        store
            .send_mode(
                branch,
                input,
                "pending".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        assert!(matches!(
            store.compact(branch, None).await,
            Err(ash_core::AshError::App(AppError::Busy))
        ));
        assert_eq!(
            store
                .claim_dispatch(branch, None)
                .await
                .unwrap()
                .unwrap()
                .0
                .id,
            input
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn fresh_inputs_grant_once_resume_consumes_permission_and_failure_pauses() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let session = crate::tests::store_root(&store, dir.path()).await;
        let branch = store.session(session).await.unwrap().selected_branch_id;
        let inject = ItemId::new();
        store
            .send_mode(
                branch,
                inject,
                "inject".into(),
                None,
                None,
                InputMode::Inject,
            )
            .await
            .unwrap();
        assert_eq!(
            store.dispatch_state(session).await.unwrap(),
            DispatchState::Idle
        );
        assert!(!store.startable_input_pending(branch).await.unwrap());
        let followup = ItemId::new();
        store
            .send_mode(
                branch,
                followup,
                "followup".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        assert_eq!(
            store.dispatch_state(session).await.unwrap(),
            DispatchState::Queued
        );
        store.pause_dispatch_scope(session).await.unwrap();
        store
            .send_mode(
                branch,
                followup,
                "followup".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        assert_eq!(
            store.dispatch_state(session).await.unwrap(),
            DispatchState::Paused
        );
        assert!(store.claim_dispatch(branch, None).await.unwrap().is_none());
        assert_eq!(
            store.resume_dispatch_scope(session).await.unwrap(),
            [session]
        );
        assert_eq!(
            store.dispatch_state(session).await.unwrap(),
            DispatchState::Resume
        );
        let (first, turn) = store.claim_dispatch(branch, None).await.unwrap().unwrap();
        assert_eq!(
            first.id, followup,
            "resume keeps startable inputs ahead of inject"
        );
        assert_eq!(
            store.dispatch_state(session).await.unwrap(),
            DispatchState::Queued
        );
        assert!(store.claim_dispatch(branch, None).await.unwrap().is_none());
        assert_eq!(
            store.dispatch_state(session).await.unwrap(),
            DispatchState::Queued
        );
        store
            .finish_execution(
                turn.id,
                TurnResult::Failed("error".into()),
                Usage::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            store.dispatch_state(session).await.unwrap(),
            DispatchState::Paused
        );
        assert!(store.claim_dispatch(branch, None).await.unwrap().is_none());
        store.resume_dispatch_scope(session).await.unwrap();
        assert_eq!(
            store
                .claim_dispatch(branch, None)
                .await
                .unwrap()
                .unwrap()
                .0
                .id,
            inject
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn regenerate_grants_in_same_transaction_and_replay_cannot_lift_pause() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let session = crate::tests::store_root(&store, dir.path()).await;
        let branch = store.session(session).await.unwrap().selected_branch_id;
        let input = ItemId::new();
        store
            .send_mode(
                branch,
                input,
                "original".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        let (_, turn) = store.claim_dispatch(branch, None).await.unwrap().unwrap();
        store
            .finish_execution(turn.id, TurnResult::Yielded, Usage::default())
            .await
            .unwrap();
        let new_branch = BranchId::new();
        let replacement = ItemId::new();
        let revision = store.session(session).await.unwrap().revision;
        let (_, _, fresh) = store
            .regenerate(turn.id, new_branch, replacement, revision)
            .await
            .unwrap();
        assert!(fresh);
        assert_eq!(
            store.dispatch_state(session).await.unwrap(),
            DispatchState::Queued
        );
        store.pause_dispatch_scope(session).await.unwrap();
        let (_, _, fresh) = store
            .regenerate(turn.id, new_branch, replacement, revision)
            .await
            .unwrap();
        assert!(!fresh);
        assert_eq!(
            store.dispatch_state(session).await.unwrap(),
            DispatchState::Paused
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn candidates_are_ordered_by_oldest_eligible_input_not_uuid() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let first = crate::tests::store_root(&store, dir.path()).await;
        let second = crate::tests::store_root(&store, dir.path()).await;
        let first_branch = store.session(first).await.unwrap().selected_branch_id;
        let second_branch = store.session(second).await.unwrap().selected_branch_id;
        store
            .send_mode(
                first_branch,
                ItemId::new(),
                "first".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        store
            .send_mode(
                second_branch,
                ItemId::new(),
                "second".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        assert_eq!(store.dispatch_candidates().await.unwrap(), [first, second]);
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn restart_clears_ordinary_authority_including_pause() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let first = crate::tests::store_root(&store, dir.path()).await;
        let second = crate::tests::store_root(&store, dir.path()).await;
        let branch = store.session(first).await.unwrap().selected_branch_id;
        store
            .send_mode(
                branch,
                ItemId::new(),
                "pending".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        store
            .set_dispatch_state(second, DispatchState::Paused)
            .await
            .unwrap();
        store.close().await.unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        assert_eq!(
            store.dispatch_state(first).await.unwrap(),
            DispatchState::Idle
        );
        assert_eq!(
            store.dispatch_state(second).await.unwrap(),
            DispatchState::Idle
        );
        assert!(store.claim_dispatch(branch, None).await.unwrap().is_none());
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn fresh_branch_switch_pauses_without_replaying_authority() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let session = crate::tests::store_root(&store, dir.path()).await;
        let branch = store.session(session).await.unwrap().selected_branch_id;
        store
            .send_mode(
                branch,
                ItemId::new(),
                "pending".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        let target = BranchId::new();
        let revision = store.session(session).await.unwrap().revision;
        store.fork(session, target, None, revision).await.unwrap();
        assert_eq!(
            store.dispatch_state(session).await.unwrap(),
            DispatchState::Paused
        );
        store.close().await.unwrap();
    }
}
