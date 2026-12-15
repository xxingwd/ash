//! Trusted same-root message; the target Item is the immutable receipt.
use super::{
    collaboration::{self, ChildSource},
    db, dispatch, get_session, session,
    startup::commit_staged,
    Result, Store,
};
use crate::session_publication::BranchScope;
use ash_core::{AppError, AshError, Input, ItemId};
use rusqlite::params;
use std::sync::Arc;
use tokio::sync::OwnedSemaphorePermit;

#[derive(Clone, Debug)]
pub struct AgentMessage {
    pub source: ChildSource,
    pub target: BranchScope,
    pub input_item: ItemId,
    pub input: Input,
}

impl Store {
    /// Submit as the selected active source, never from user-provided provenance.
    /// Exact replay returns unit without reacquiring dispatch or publishing.
    pub(crate) async fn send_agent_message(
        &self,
        message: AgentMessage,
        route: Arc<str>,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Result<()> {
        let control = self.control.clone();
        let wake = self.input_changes.clone();
        self.writer_call(move |c, owners| {
            let _permit = permit;
            let flags = control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            let owners = owners.sessions()?;
            let AgentMessage {
                source,
                target,
                input_item,
                input,
            } = message;
            let tx = c.transaction().map_err(db)?;
            let staged = (|| {
                if session::replay_agent(
                    &tx,
                    target,
                    input_item,
                    &input,
                    source.scope,
                    source.item,
                )? {
                    // The typed Agent source stores its globally unique ItemId
                    // and session. Derive the original branch from that Item,
                    // not from whatever branch is selected on retry.
                    let matches: bool = tx
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM items
                        WHERE id=?1 AND session_id=?2 AND branch_id=?3)
                        AND NOT EXISTS(SELECT 1 FROM flat_agent_creations WHERE input_item_id=?4)
                        AND NOT EXISTS(SELECT 1 FROM imported_agent_creations WHERE input_item_id=?4)",
                            params![
                                source.item.to_string(),
                                source.scope.session_id.to_string(),
                                source.scope.branch_id.to_string(),
                                input_item.to_string()
                            ],
                            |r| r.get(0),
                        )
                        .map_err(db)?;
                    if !matches {
                        return Err(AppError::Conflict.into());
                    }
                    owners
                        .get(&target.session_id)
                        .ok_or(AppError::StorageUnavailable)?
                        .publication
                        .check_valid()?;
                    return Ok(None);
                }
                let sender = get_session(&tx, source.scope.session_id)?;
                let receiver = get_session(&tx, target.session_id)?;
                let (root, child) = if receiver.parent_id == Some(sender.id) {
                    (&sender, &receiver)
                } else if sender.parent_id == Some(receiver.id) {
                    (&receiver, &sender)
                } else {
                    return Err(AppError::Forbidden.into());
                };
                if !collaboration::eligible_child(&tx, root, child, &route)? {
                    return Err(AppError::Forbidden.into());
                }
                if flags.is_stopping(&sender)
                    || flags.is_stopping(&receiver)
                    || dispatch::state(&tx, sender.id)?.is_paused()
                {
                    return Err(AppError::Busy.into());
                }
                let source_owner = owners.get(&sender.id).ok_or(AppError::StorageUnavailable)?;
                source_owner.publication.check_valid()?;
                source_owner.check_scope(source.scope)?;
                session::require_consumed_source(&tx, source.scope, source.item)?;
                owners
                    .get(&receiver.id)
                    .ok_or(AppError::StorageUnavailable)?
                    .stage_agent_message(
                        &tx,
                        target,
                        input_item,
                        &input,
                        source.scope,
                        source.item,
                    ).map(Some)
            })();
            let publication = commit_staged(tx, staged).inspect_err(|error| {
                if matches!(error, AshError::App(AppError::OutcomeUnknown)) {
                    if let Some(owner) = owners.get_mut(&target.session_id) {
                        owner.publication.invalidate();
                    }
                }
            })?;
            if let Some((publication, should_wake)) = publication {
                owners
                    .get_mut(&target.session_id)
                    .ok_or(AppError::StorageUnavailable)?
                    .publication
                    .publish(publication);
                if should_wake { wake.ready.notify_one(); }
            }
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
#[path = "agent_messages_tests.rs"]
mod tests;
