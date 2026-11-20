//! Runtime-facing branch operations over the canonical Turn/Item store.
use super::{db, encode, get_session, now, transactions, workspaces, Result, Store};
use crate::{
    domain::{BranchAction, BranchPreparation},
    Origin,
};
use ash_core::{
    AppError, AshError, BranchId, Input, Item, ItemBody, ItemId, MessageSource, ProviderBoundary,
    SessionId, Turn, TurnBranch, TurnCursor, TurnHead, TurnId,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::sync::Arc;

fn existing(c: &Connection, id: BranchId) -> Result<Option<TurnBranch>> {
    match transactions::get_branch(c, id) {
        Ok(value) => Ok(Some(value)),
        Err(AshError::App(AppError::NotFound)) => Ok(None),
        Err(error) => Err(error),
    }
}
fn initial(c: &Connection, id: TurnId) -> Result<Item> {
    let turn = transactions::get_turn(c, id)?;
    let item_id: ItemId = c
        .query_row(
            "SELECT id FROM items WHERE turn_id=?1 AND position=0",
            [id.to_string()],
            |row| super::id(row, "id"),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::Conflict)?;
    let item = transactions::get_item(c, item_id)?;
    if item.position != 0
        || item.turn_id != turn.id
        || !matches!(
            item.body,
            ItemBody::Message {
                source: MessageSource::User,
                submission: Some(_),
                ..
            }
        )
    {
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

impl Store {
    pub async fn compact(&self, branch: BranchId) -> Result<Turn> {
        self.call(move |c| transactions::compact(c, branch, TurnId::new(), &now()))
            .await
    }
    pub async fn prepare_branch(
        &self,
        session: SessionId,
        action: BranchAction,
        revision: u64,
    ) -> Result<BranchPreparation> {
        self.call(move |c| prepare(c, session, &action, revision))
            .await
    }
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
    pub async fn select_branch(
        &self,
        session: SessionId,
        target: BranchId,
        revision: u64,
    ) -> Result<TurnBranch> {
        self.call(move |c| {
            let tx=begin(c)?;
            let action=BranchAction::Select {branch_id:target};
            if prepare(&tx,session,&action,revision)?==BranchPreparation::Replay {return transactions::get_branch(&tx,target);}
            let mut branch=transactions::get_branch(&tx,target)?;
            let active:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM turns WHERE session_id=?1 AND state_kind='running')",[session.to_string()],|r|r.get(0)).map_err(db)?;
            if active {return Err(AppError::Busy.into());}
            // Returning to a branch cannot reuse provider continuation produced before the switch.
            branch.provider_floor=match branch.head {
                Some(TurnHead::Fixed {cursor:TurnCursor::EndOfTurn {turn_id}})=>Some(ProviderBoundary::ThroughTurn {turn_id}),
                Some(TurnHead::Fixed {cursor:TurnCursor::ThroughItem {turn_id,item_id}})=>Some(ProviderBoundary::ThroughItem {turn_id,item_id}),
                Some(TurnHead::Running {..})=>return Err(AppError::Busy.into()), None=>None,
            };
            tx.execute("UPDATE branches SET provider_floor=?2 WHERE id=?1",params![target.to_string(),branch.provider_floor.as_ref().map(encode).transpose()?]).map_err(db)?;
            tx.execute("UPDATE sessions SET selected_branch_id=?2,revision=revision+1 WHERE id=?1",params![session.to_string(),target.to_string()]).map_err(db)?;
            tx.commit().map_err(db)?; Ok(branch)
        }).await
    }
    pub async fn copy_session(&self, source: SessionId, destination: SessionId) -> Result<()> {
        self.call(move |c| {
            let tx=begin(c)?;
            let original=get_session(&tx,source)?;
            match get_session(&tx,destination) {
                Ok(found) => return if found.origin==Some(Origin {session_id:source}) && found.project_id==original.project_id && found.parent_id.is_none() && found.root_id==destination {Ok(())} else {Err(AppError::Conflict.into())},
                Err(AshError::App(AppError::NotFound))=>{}, Err(error)=>return Err(error),
            }
            let time=now(); let mut copied=original.clone(); copied.id=destination;copied.parent_id=None;copied.root_id=destination;copied.selected_branch_id=BranchId::new();copied.origin=Some(Origin {session_id:source});copied.archived=false;copied.revision=0;copied.created_at=time.clone();copied.updated_at=time;
            tx.execute_batch("PRAGMA defer_foreign_keys=ON;").map_err(db)?;
            tx.execute("INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,title,config,archived,revision,origin,created_at,updated_at) VALUES(?1,?2,NULL,?1,?3,?4,?5,?6,0,0,?7,?8,?8)",params![destination.to_string(),copied.project_id.to_string(),copied.selected_branch_id.to_string(),copied.name,copied.title,encode(&copied.config)?,encode(&copied.origin)?,copied.created_at]).map_err(db)?;
            workspaces::bind_in(&tx,destination,workspaces::project_in(&tx,source)?)?;
            transactions::copy_in(&tx,source,&copied)?;
            tx.commit().map_err(db)
        }).await
    }
}
