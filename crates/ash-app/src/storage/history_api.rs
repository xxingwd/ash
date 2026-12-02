//! Branch operations over the canonical Turn/Item store.
use super::{bots, db, encode, get_session, now, transactions, workspaces, Result, Store};
use crate::{
    domain::{BranchAction, BranchPreparation},
    harness::{ExecutionEnvironment, ExecutionRole},
    models::SharedCatalog,
    BranchChange, Change, Origin, Session,
};
#[cfg(test)]
use ash_core::ItemId;
use ash_core::{
    AppError, AshError, BranchId, CancellationToken, Input, Item, ItemBody, MessageSource,
    ProviderBoundary, SessionId, Turn, TurnBranch, TurnCursor, TurnHead, TurnId,
};
use rusqlite::{params, Connection, Transaction};
use std::sync::Arc;

fn existing(c: &Connection, id: BranchId) -> Result<Option<TurnBranch>> {
    match transactions::get_branch(c, id) {
        Ok(value) => Ok(Some(value)),
        Err(AshError::App(AppError::NotFound)) => Ok(None),
        Err(error) => Err(error),
    }
}
fn initial(c: &Connection, id: TurnId) -> Result<Item> {
    transactions::get_turn(c, id)?;
    let item = super::turns::read_initial_item(c, id)?;
    if !matches!(
        item.body,
        ItemBody::Message {
            source: MessageSource::User,
            submission: Some(_),
            ..
        }
    ) {
        return Err(AppError::Conflict.into());
    }
    Ok(item)
}
fn fingerprint(c: &Connection, action: &BranchAction) -> Result<serde_json::Value> {
    Ok(match action {
        BranchAction::Fork { after, .. } => serde_json::json!({"kind":"fork","after":after}),
        BranchAction::Edit { item_id, .. } => serde_json::json!({"kind":"edit","item_id":item_id}),
        BranchAction::Regenerate {
            turn_id,
            input_item_id,
            ..
        } => {
            serde_json::json!({"kind":"regenerate","item_id":initial(c,*turn_id)?.id,"new_item":input_item_id})
        }
        BranchAction::Select { .. } => return Err(AppError::Conflict.into()),
    })
}
fn prepare(
    c: &Connection,
    session: SessionId,
    action: &BranchAction,
    revision: u64,
) -> Result<BranchPreparation> {
    let owner = get_session(c, session)?;
    if let BranchAction::Select { branch_id } = action {
        let target = transactions::get_branch(c, *branch_id)?;
        if target.session_id != session {
            return Err(AppError::Conflict.into());
        }
        if owner.selected_branch_id == *branch_id {
            return Ok(BranchPreparation::Replay);
        }
    } else if let Some(target) = existing(c, action.branch_id())? {
        if target.session_id != session || target.request != fingerprint(c, action)? {
            return Err(AppError::Conflict.into());
        }
        return Ok(BranchPreparation::Replay);
    }
    if owner.revision != revision
        || owner.archived
        || super::get_project(c, owner.project_id)?.archived
    {
        return Err(AppError::Conflict.into());
    }
    let selected = transactions::get_branch(c, owner.selected_branch_id)?;
    match action {
        BranchAction::Fork {
            after: Some(cursor),
            ..
        } => {
            if !transactions::cursor_visible(c, &selected, *cursor)? {
                return Err(AppError::Conflict.into());
            }
        }
        BranchAction::Edit { item_id, .. }
        | BranchAction::Regenerate {
            input_item_id: item_id,
            ..
        } => {
            let id = match action {
                BranchAction::Regenerate { turn_id, .. } => initial(c, *turn_id)?.id,
                _ => *item_id,
            };
            let item = transactions::get_item(c, id)?;
            if item.session_id != session
                || !matches!(
                    item.body,
                    ItemBody::Message {
                        source: MessageSource::User,
                        submission: Some(_),
                        ..
                    }
                )
                || !transactions::cursor_visible(
                    c,
                    &selected,
                    TurnCursor::ThroughItem {
                        turn_id: item.turn_id,
                        item_id: id,
                    },
                )?
            {
                return Err(AppError::Conflict.into());
            }
        }
        _ => {}
    }
    Ok(BranchPreparation::Apply)
}
fn begin(c: &mut Connection) -> Result<Transaction<'_>> {
    c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(db)
}

fn edit_draft(c: &Connection, action: &BranchAction) -> Result<Option<Input>> {
    if let BranchAction::Edit { item_id, .. } = action {
        let item = transactions::get_item(c, *item_id)?;
        let ItemBody::Message { content, .. } = &item.body else {
            return Err(AppError::Conflict.into());
        };
        Ok(Some(crate::turn_parts::content(content)))
    } else {
        Ok(None)
    }
}

fn select_in(tx: &Transaction<'_>, session: SessionId, target: BranchId) -> Result<TurnBranch> {
    let mut branch = transactions::get_branch(tx, target)?;
    let active: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM turns WHERE session_id=?1 AND state_kind='running')",
            [session.to_string()],
            |r| r.get(0),
        )
        .map_err(db)?;
    if active {
        return Err(AppError::Busy.into());
    }
    // Returning to a branch cannot reuse provider continuation produced before the switch.
    branch.provider_floor = match branch.head {
        Some(TurnHead::Fixed {
            cursor: TurnCursor::EndOfTurn { turn_id },
        }) => Some(ProviderBoundary::ThroughTurn { turn_id }),
        Some(TurnHead::Fixed {
            cursor: TurnCursor::ThroughItem { turn_id, item_id },
        }) => Some(ProviderBoundary::ThroughItem { turn_id, item_id }),
        Some(TurnHead::Running { .. }) => return Err(AppError::Busy.into()),
        None => None,
    };
    tx.execute(
        "UPDATE branches SET provider_floor=?2 WHERE id=?1",
        params![
            target.to_string(),
            branch.provider_floor.as_ref().map(encode).transpose()?
        ],
    )
    .map_err(db)?;
    tx.execute("UPDATE sessions SET selected_branch_id=?2,dispatch_state='paused',revision=revision+1 WHERE id=?1",params![session.to_string(),target.to_string()]).map_err(db)?;
    Ok(branch)
}

/// A target-local admission barrier, not a dispatch permission. Dropping it
/// also wakes Stop/Drain and any dispatch attempt skipped during the change.
struct BranchBarrier {
    store: Store,
    session: SessionId,
}
impl Drop for BranchBarrier {
    fn drop(&mut self) {
        self.store.control.write().branches.remove(&self.session);
        self.store.notify_input(self.session, false);
    }
}

enum BranchAdmission {
    Replay(Box<BranchChange>),
    Apply {
        barrier: BranchBarrier,
        retired: Option<CancellationToken>,
    },
}

pub(crate) struct CompactionClaim {
    pub session: Session,
    pub turn: Turn,
    pub environment: ExecutionEnvironment,
    pub models: Arc<crate::Models>,
}

impl Store {
    pub(crate) async fn claim_compaction(
        &self,
        id: SessionId,
        revision: u64,
        catalog: SharedCatalog,
    ) -> Result<CompactionClaim> {
        let control = self.control.clone();
        self.call(move |c| {
            let flags = control.read();
            let tx = c.transaction().map_err(db)?;
            let session = get_session(&tx, id)?;
            if bots::bot_thread_owner(&tx, id)?.is_some() {
                return Err(AppError::Forbidden.into());
            }
            if revision != session.revision {
                return Err(AppError::Conflict.into());
            }
            if flags.is_stopping(&session) {
                return Err(AppError::Busy.into());
            }
            let role = if bots::bot_enabled(&tx, id)?.is_some() {
                ExecutionRole::Bot
            } else {
                ExecutionRole::Ordinary
            };
            // Resolve before creating the new head so a model change records the
            // previous provider boundary. A rejected claim rolls both changes back.
            let (session, models) =
                super::resolve_session_model_in(&tx, session, role.is_bot(), &catalog)?;
            let branch = session.selected_branch_id;
            let turn = transactions::compact_in(&tx, branch, TurnId::new(), &now(), None)?;
            let workspace = workspaces::workspace_in(&tx, id)?;
            let session = get_session(&tx, id)?;
            tx.commit().map_err(db)?;
            Ok(CompactionClaim {
                session,
                turn,
                environment: ExecutionEnvironment { workspace, role },
                models,
            })
        })
        .await
    }

    #[cfg(test)]
    pub async fn compact(&self, branch: BranchId, revision: Option<u64>) -> Result<Turn> {
        let control = self.control.clone();
        self.call(move |c| {
            let flags = control.read();
            let branch_record = transactions::get_branch(c, branch)?;
            if flags.is_stopping(&get_session(c, branch_record.session_id)?) {
                return Err(AppError::Busy.into());
            }
            transactions::compact(c, branch, TurnId::new(), &now(), revision)
        })
        .await
    }
    async fn admit_branch_change(
        &self,
        session: SessionId,
        action: BranchAction,
        revision: u64,
    ) -> Result<BranchAdmission> {
        let store = self.clone();
        self.call(move |c| {
            let owner = get_session(c, session)?;
            let mut flags = store.control.write();
            if flags.is_stopping(&owner) {
                return Err(AppError::Busy.into());
            }
            if prepare(c, session, &action, revision)? == BranchPreparation::Replay {
                let draft = edit_draft(c, &action)?;
                drop(flags);
                return Ok(BranchAdmission::Replay(Box::new(
                    store.branch_change_in(c, session, draft)?,
                )));
            }
            let branch = transactions::get_branch(c, owner.selected_branch_id)?;
            let retired = match branch.head {
                Some(TurnHead::Running { turn_id }) => {
                    let execution = store.execution_signals(turn_id);
                    execution.cancel.cancel();
                    Some(execution.retired)
                }
                _ => None,
            };
            store
                .goal_drivers
                .lock()
                .disarm(owner.root_id, crate::GoalDisarmReason::Branch);
            flags.branches.insert(session);
            drop(flags);
            Ok(BranchAdmission::Apply {
                barrier: BranchBarrier { store, session },
                retired,
            })
        })
        .await
    }

    pub(crate) async fn change_branch(
        &self,
        session: SessionId,
        action: BranchAction,
        revision: u64,
    ) -> Result<BranchChange> {
        let admission = self
            .admit_branch_change(session, action.clone(), revision)
            .await?;
        match admission {
            BranchAdmission::Replay(change) => Ok(*change),
            BranchAdmission::Apply { barrier, retired } => {
                if let Some(retired) = retired {
                    tokio::select! {
                        _ = self.shutdown.cancelled() => return Err(AppError::StorageUnavailable.into()),
                        _ = retired.cancelled() => {}
                    }
                }
                self.commit_branch_change(barrier, action).await
            }
        }
    }

    async fn commit_branch_change(
        &self,
        barrier: BranchBarrier,
        action: BranchAction,
    ) -> Result<BranchChange> {
        let store = self.clone();
        let session = barrier.session;
        self.call(move |c| {
            let flags = store.control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            let tx = begin(c)?;
            let owner = get_session(&tx, session)?;
            // Normal writes affecting the target are blocked by the reservation.
            // Execution settlement may advance the revision, so recheck the action
            // against that final committed head rather than the old running head.
            prepare(&tx, session, &action, owner.revision)?;
            let draft = match &action {
                BranchAction::Fork { branch_id, after } => {
                    transactions::fork_in(
                        &tx,
                        session,
                        *branch_id,
                        *after,
                        fingerprint(&tx, &action)?,
                    )?;
                    None
                }
                BranchAction::Regenerate {
                    branch_id,
                    turn_id,
                    input_item_id,
                } => {
                    let original = initial(&tx, *turn_id)?;
                    transactions::regenerate_in(
                        &tx,
                        original.id,
                        *branch_id,
                        *input_item_id,
                        TurnId::new(),
                        &now(),
                    )?;
                    None
                }
                BranchAction::Edit { branch_id, item_id } => {
                    let (_, draft) = transactions::edit_in(&tx, *item_id, *branch_id)?;
                    Some(draft)
                }
                BranchAction::Select { branch_id } => {
                    select_in(&tx, session, *branch_id)?;
                    None
                }
            };
            tx.commit().map_err(db)?;
            drop(flags);
            {
                let mut observers = store.observers.lock();
                observers.publish(
                    Change::SessionChanged {
                        session_id: session,
                    },
                    Some(&owner),
                );
                observers.publish(
                    Change::BranchesChanged {
                        session_id: session,
                    },
                    Some(&owner),
                );
            }
            drop(barrier);
            store.branch_change_in(c, session, draft)
        })
        .await
    }
    #[cfg(test)]
    pub async fn fork(
        &self,
        session: SessionId,
        new_branch: BranchId,
        after: Option<TurnCursor>,
        revision: u64,
    ) -> Result<TurnBranch> {
        self.call(move |c| {
            let tx = begin(c)?;
            let action = BranchAction::Fork {
                branch_id: new_branch,
                after,
            };
            let state = prepare(&tx, session, &action, revision)?;
            if state == BranchPreparation::Replay {
                return transactions::get_branch(&tx, new_branch);
            }
            let branch =
                transactions::fork_in(&tx, session, new_branch, after, fingerprint(&tx, &action)?)?;
            tx.commit().map_err(db)?;
            Ok(branch)
        })
        .await
    }
    #[cfg(test)]
    pub async fn edit(
        &self,
        item: ItemId,
        new_branch: BranchId,
        revision: u64,
    ) -> Result<(TurnBranch, Input)> {
        self.call(move |c| {
            let tx = begin(c)?;
            let session = transactions::get_item(&tx, item)?.session_id;
            let action = BranchAction::Edit {
                branch_id: new_branch,
                item_id: item,
            };
            prepare(&tx, session, &action, revision)?;
            let result = transactions::edit_in(&tx, item, new_branch)?;
            tx.commit().map_err(db)?;
            Ok(result)
        })
        .await
    }
    #[cfg(test)]
    pub async fn regenerate(
        &self,
        turn: TurnId,
        new_branch: BranchId,
        input: ItemId,
        revision: u64,
    ) -> Result<(TurnBranch, Arc<Item>, bool)> {
        self.call(move |c| {
            let tx = begin(c)?;
            let original = initial(&tx, turn)?;
            let action = BranchAction::Regenerate {
                branch_id: new_branch,
                turn_id: turn,
                input_item_id: input,
            };
            let fresh =
                prepare(&tx, original.session_id, &action, revision)? == BranchPreparation::Apply;
            if !fresh {
                return Ok((
                    transactions::get_branch(&tx, new_branch)?,
                    Arc::new(transactions::get_item(&tx, input)?),
                    false,
                ));
            }
            let (branch, item) = transactions::regenerate_in(
                &tx,
                original.id,
                new_branch,
                input,
                TurnId::new(),
                &now(),
            )?;
            tx.commit().map_err(db)?;
            Ok((branch, Arc::new(item), true))
        })
        .await
    }
    #[cfg(test)]
    pub async fn select_branch(
        &self,
        session: SessionId,
        target: BranchId,
        revision: u64,
    ) -> Result<TurnBranch> {
        self.call(move |c| {
            let tx = begin(c)?;
            let action = BranchAction::Select { branch_id: target };
            if prepare(&tx, session, &action, revision)? == BranchPreparation::Replay {
                return transactions::get_branch(&tx, target);
            }
            let branch = select_in(&tx, session, target)?;
            tx.commit().map_err(db)?;
            Ok(branch)
        })
        .await
    }
    pub async fn copy_session(
        &self,
        source: SessionId,
        destination: SessionId,
    ) -> Result<Option<Session>> {
        let changes = self.input_changes.clone();
        let control = self.control.clone();
        self.call(move |c| {
            let control = control.read();
            let tx = begin(c)?;
            let original = get_session(&tx, source)?;
            if bots::bot_thread_owner(&tx, source)?.is_some() {
                return Err(AppError::Forbidden.into());
            }
            let origin = Some(Origin { session_id: source });
            match get_session(&tx, destination) {
                Ok(found) => {
                    return if found.origin == origin
                        && found.project_id == original.project_id
                        && found.parent_id.is_none()
                        && found.root_id == destination
                    {
                        Ok(None)
                    } else {
                        Err(AppError::Conflict.into())
                    };
                }
                Err(AshError::App(AppError::NotFound)) => {}
                Err(error) => return Err(error),
            }
            if control.shutdown {
                return Err(AppError::Busy.into());
            }
            super::ensure_session_id_available(&tx, destination)?;
            let time = now();
            let selected = original.selected_branch_id;
            let mut copied = Session {
                id: destination,
                parent_id: None,
                root_id: destination,
                selected_branch_id: BranchId::new(),
                origin,
                archived: false,
                revision: 0,
                created_at: time.clone(),
                updated_at: time,
                ..original
            };
            tx.execute_batch("PRAGMA defer_foreign_keys=ON;").map_err(db)?;
            tx.execute("INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,title,config,archived,revision,origin,created_at,updated_at) VALUES(?1,?2,NULL,?1,?3,?4,?5,?6,0,0,?7,?8,?8)",params![destination.to_string(),copied.project_id.to_string(),copied.selected_branch_id.to_string(),copied.name,copied.title,encode(&copied.config)?,encode(&copied.origin)?,copied.created_at]).map_err(db)?;
            workspaces::bind_in(&tx, destination, workspaces::project_in(&tx, source)?)?;
            copied.selected_branch_id = transactions::copy_in(&tx, source, selected, &copied)?;
            tx.commit().map_err(db)?;
            changes.notify_copy(copied.id);
            Ok(Some(copied))
        }).await
    }
}
