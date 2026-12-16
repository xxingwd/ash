//! Trusted timer ingress for Bot schedules. The caller owns Bot admission,
//! the occurrence ledger, and the outer writer transaction.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScheduledInputResult {
    Queued(ItemId),
    Replay(ItemId),
    Coalesced,
}

#[must_use = "publish only after the queue and occurrence ledger have committed"]
pub(crate) struct ScheduledInputStage {
    pub result: ScheduledInputResult,
    pub publication: Option<Publication>,
    pub wake: bool,
}

impl ScheduledInputStage {
    fn unchanged(result: ScheduledInputResult) -> Self {
        Self {
            result,
            publication: None,
            wake: false,
        }
    }
}

impl SessionOwner {
    /// Stage a trusted text delivery without committing or notifying watchers.
    /// The caller must handle an uncertain outer commit by invalidating the
    /// owner and recovering its state from storage before another operation.
    #[expect(
        clippy::too_many_arguments,
        reason = "exact occurrence and delivery scope are explicit"
    )]
    pub(crate) fn stage_scheduled_input(
        &self,
        tx: &Transaction<'_>,
        scope: BranchScope,
        item: ItemId,
        schedule_id: Uuid,
        scheduled_at: i64,
        text: &str,
        mode: InputMode,
    ) -> Result<ScheduledInputStage> {
        self.check_scope(scope)?;
        let selected = self.current_branch(tx)?;
        if !matches!(mode, InputMode::Followup | InputMode::Inject) {
            return Err(AppError::Conflict.into());
        }
        let input = Input::user(text);
        validate_input_size(&input, model_history::MAX_PREFIX_BYTES)?;
        let source = InputSource::ScheduledTask {
            schedule_id,
            scheduled_at,
        };
        if replay_input(tx, scope, item, Some(mode), source, &input)? {
            return Ok(ScheduledInputStage::unchanged(
                ScheduledInputResult::Replay(item),
            ));
        }
        let pending =
            selected.prepare_input(item, source, &input, mode, self.run.inbox.stopping())?;
        let coalesced: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM queue q JOIN items i ON i.id=q.item_id
                AND i.session_id=q.session_id AND i.branch_id=q.branch_id
                WHERE q.session_id=?1 AND q.branch_id=?2 AND i.position IS NULL
                    AND i.kind='message' AND i.visibility='public' AND i.provider IS NULL
                    AND json_extract(i.body,'$.source')='scheduled_task'
                    AND json_extract(i.body,'$.schedule_id')=?3)",
                params![
                    scope.session_id.to_string(),
                    scope.branch_id.to_string(),
                    schedule_id.to_string()
                ],
                |r| r.get(0),
            )
            .map_err(db)?;
        if coalesced {
            return Ok(ScheduledInputStage::unchanged(
                ScheduledInputResult::Coalesced,
            ));
        }
        let (publication, wake) = self.stage_input(tx, selected, pending, false)?;
        Ok(ScheduledInputStage {
            result: ScheduledInputResult::Queued(item),
            publication: Some(publication),
            wake,
        })
    }
}

#[cfg(test)]
#[path = "scheduled_input_tests.rs"]
mod tests;
