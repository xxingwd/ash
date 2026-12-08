//! Revisioned Goal facts; no scheduling permissions or operation ledger live here.
use super::{
    db, decode, encode, get_project, get_session, id, integer, natural, now, transactions, Result,
    Store,
};
use crate::goals::{GoalAction, GoalRecord, GoalState, ValidatedGoalAction, GOAL_BYTES};
use crate::Session;
use ash_core::{
    AppError, BranchId, ByteCount, Input, InputMode, Item, ItemId, MessageSource, Reference,
    SessionId, ToolContext, Turn, TurnCursor, TurnHead, TurnId, TurnState,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::sync::Arc;

pub(crate) type GoalClaim = (Session, Arc<Item>, Arc<Turn>);

fn root(c: &Connection, session: SessionId) -> Result<()> {
    let session = get_session(c, session)?;
    check_root(&session)
}

fn check_root(session: &Session) -> Result<()> {
    if session.parent_id.is_some() || session.root_id != session.id {
        return Err(AppError::Forbidden.into());
    }
    Ok(())
}

fn record(row: &rusqlite::Row<'_>) -> rusqlite::Result<GoalRecord> {
    Ok(GoalRecord {
        session_id: id(row, "session_id")?,
        revision: natural(row, "revision")?,
        goal: row
            .get::<_, Option<String>>("goal")?
            .map(decode)
            .transpose()?,
        updated_by: row
            .get::<_, Option<String>>("updated_by")?
            .map(decode)
            .transpose()?,
    })
}

fn read(c: &Connection, session: SessionId) -> Result<GoalRecord> {
    root(c, session)?;
    read_record(c, session)
}

fn read_record(c: &Connection, session: SessionId) -> Result<GoalRecord> {
    c.query_row(
        "SELECT * FROM goals WHERE session_id=?1",
        [session.to_string()],
        record,
    )
    .optional()
    .map_err(db)
    .map(|record| {
        record.unwrap_or(GoalRecord {
            session_id: session,
            revision: 0,
            goal: None,
            updated_by: None,
        })
    })
}

fn evidence_owner(c: &Connection, owner: SessionId, target: SessionId) -> Result<()> {
    let session = get_session(c, target)?;
    if session.id == owner || (session.parent_id == Some(owner) && session.root_id == owner) {
        Ok(())
    } else {
        Err(AppError::Forbidden.into())
    }
}
/// Read only identities and sizes. Evidence checks never restore input/provider/image bodies.
fn item_position(c: &Connection, session: SessionId, turn: TurnId, item: ItemId) -> Result<u64> {
    c.query_row(
        "SELECT position FROM items WHERE id=?1 AND session_id=?2 AND turn_id=?3",
        params![item.to_string(), session.to_string(), turn.to_string()],
        |row| natural(row, "position"),
    )
    .optional()
    .map_err(db)?
    .ok_or(AppError::NotFound.into())
}
fn confirmed_item(
    c: &Connection,
    owner: SessionId,
    target: SessionId,
    item: ItemId,
    content_index: Option<u64>,
) -> Result<()> {
    evidence_owner(c, owner, target)?;
    let metadata = c
        .query_row(
            "SELECT session_id,turn_id,position,kind,
            json_type(body,'$.submission')='object' AS submitted,
            json_extract(body,'$.progress.kind') AS progress,
            CASE WHEN kind='message' THEN json_array_length(body,'$.content')
                WHEN json_type(body,'$.progress.result.Ok')='object'
                THEN json_array_length(body,'$.progress.result.Ok.attachments') END AS contents
         FROM items WHERE id=?1",
            [item.to_string()],
            |row| {
                Ok((
                    id::<SessionId>(row, "session_id")?,
                    id::<TurnId>(row, "turn_id")?,
                    natural(row, "position")?,
                    row.get::<_, String>("kind")?,
                    row.get::<_, Option<bool>>("submitted")?.unwrap_or(false),
                    row.get::<_, Option<String>>("progress")?,
                    row.get::<_, Option<i64>>("contents")?,
                ))
            },
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    let (session, turn_id, position, kind, submitted, progress, contents) = metadata;
    let contents = contents.map(u64::try_from).transpose().map_err(db)?;
    if session != target {
        return Err(AppError::Forbidden.into());
    }
    let turn = transactions::get_turn(c, turn_id)?;
    let consumed = match turn.state {
        TurnState::Running {
            consumed_through, ..
        }
        | TurnState::Finished {
            consumed_through, ..
        } => consumed_through,
        _ => return Err(AppError::Conflict.into()),
    };
    if submitted
        && item_position(c, target, turn_id, consumed.ok_or(AppError::Conflict)?)? < position
    {
        return Err(AppError::Conflict.into());
    }
    if (kind == "tool" && progress.as_deref() != Some("finished"))
        || (kind == "summary" && progress.as_deref() == Some("running"))
    {
        return Err(AppError::Conflict.into());
    }
    if content_index.is_some_and(|index| contents.is_none_or(|count| index >= count)) {
        return Err(AppError::NotFound.into());
    }
    Ok(())
}

pub(super) fn visible_cursor(
    c: &Connection,
    session: SessionId,
    mut current: TurnHead,
    target: TurnCursor,
) -> Result<bool> {
    let mut seen = std::collections::HashSet::new();
    loop {
        let (turn_id, last, fixed_end) = match current {
            TurnHead::Running { turn_id } => (turn_id, None, false),
            TurnHead::Fixed {
                cursor: TurnCursor::EndOfTurn { turn_id },
            } => (turn_id, None, true),
            TurnHead::Fixed {
                cursor: TurnCursor::ThroughItem { turn_id, item_id },
            } => (turn_id, Some(item_id), false),
        };
        if !seen.insert(turn_id) {
            return Err(AppError::Conflict.into());
        }
        let turn = transactions::get_turn(c, turn_id)?;
        if turn.session_id != session
            || (fixed_end && !matches!(turn.state, TurnState::Finished { .. }))
        {
            return Err(AppError::Conflict.into());
        }
        let parent = match &turn.state {
            TurnState::Running { parent, .. } | TurnState::Finished { parent, .. } => *parent,
            _ => return Err(AppError::Conflict.into()),
        };
        let valid = match target {
            TurnCursor::EndOfTurn { turn_id } => {
                turn.id == turn_id
                    && last.is_none()
                    && matches!(turn.state, TurnState::Finished { .. })
            }
            TurnCursor::ThroughItem { turn_id, item_id } if turn.id == turn_id => {
                let position = item_position(c, session, turn_id, item_id)?;
                last.map(|last| {
                    item_position(c, session, turn_id, last).map(|last| position <= last)
                })
                .transpose()?
                .unwrap_or(true)
            }
            _ => false,
        };
        if valid {
            return Ok(true);
        }
        let Some(parent) = parent else {
            return Ok(false);
        };
        current = TurnHead::Fixed { cursor: parent };
    }
}
fn slice_visible(c: &Connection, session: SessionId, target: TurnCursor) -> Result<bool> {
    let roots = super::query(
        c,
        "SELECT head,fork FROM branches WHERE session_id=?1",
        [session.to_string()],
        |row| {
            Ok((
                row.get::<_, Option<String>>("head")?
                    .map(decode::<TurnHead>)
                    .transpose()?,
                row.get::<_, Option<String>>("fork")?
                    .map(decode::<TurnCursor>)
                    .transpose()?,
            ))
        },
    )?;
    for (head, fork) in roots {
        for root in head
            .into_iter()
            .chain(fork.map(|cursor| TurnHead::Fixed { cursor }))
        {
            if visible_cursor(c, session, root, target)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub(super) fn evidence(c: &Connection, owner: SessionId, reference: &Reference) -> Result<()> {
    match reference {
        Reference::Invocation { .. } => Err(AppError::Forbidden.into()),
        Reference::Item { target } => confirmed_item(
            c,
            owner,
            target.session_id,
            target.item_id,
            target.content_index,
        ),
        Reference::Turn { target } => {
            evidence_owner(c, owner, target.session_id)?;
            let turn = transactions::get_turn(c, target.turn_id)?;
            if turn.session_id != target.session_id
                || !matches!(
                    turn.state,
                    TurnState::Running { .. } | TurnState::Finished { .. }
                )
            {
                return Err(AppError::Conflict.into());
            }
            Ok(())
        }
        Reference::Selection { session_id, items } => {
            if items.is_empty() {
                return Err(AppError::Conflict.into());
            }
            for id in items {
                confirmed_item(c, owner, *session_id, *id, None)?;
            }
            Ok(())
        }
        Reference::Slice { session_id, cursor } => {
            evidence_owner(c, owner, *session_id)?;
            let valid = slice_visible(c, *session_id, *cursor)?;
            if valid {
                if let TurnCursor::ThroughItem { item_id, .. } = cursor {
                    confirmed_item(c, owner, *session_id, *item_id, None)?;
                }
                Ok(())
            } else {
                Err(AppError::Conflict.into())
            }
        }
    }
}

pub(super) fn update(
    c: &mut Connection,
    session: SessionId,
    expected: u64,
    action: ValidatedGoalAction,
    updated_by: Option<Reference>,
) -> Result<GoalRecord> {
    let action = action.into_action();
    let tx = c.transaction().map_err(db)?;
    let current = read(&tx, session)?;
    if current.revision != expected {
        return Err(AppError::Conflict.into());
    }
    if let Some(source) = &updated_by {
        let (owner, turn) = match source {
            Reference::Invocation { target } => (target.session_id, target.turn_id),
            Reference::Turn { target } => (target.session_id, target.turn_id),
            _ => return Err(AppError::Forbidden.into()),
        };
        let turn = transactions::get_turn(&tx, turn)?;
        if owner != session
            || turn.session_id != session
            || !matches!(turn.state, TurnState::Running { .. })
        {
            return Err(AppError::Conflict.into());
        }
    }
    if let GoalAction::Complete {
        evidence: references,
        ..
    } = &action
    {
        for reference in references {
            evidence(&tx, session, reference)?;
        }
    }
    let revision = integer(current.revision)?
        .checked_add(1)
        .ok_or(AppError::Conflict)?;
    let result = GoalRecord {
        session_id: session,
        revision: revision as u64,
        goal: action.apply(current.goal)?,
        updated_by,
    };
    let mut bytes = ByteCount::default();
    serde_json::to_writer(&mut bytes, &result).map_err(db)?;
    if bytes.0 > GOAL_BYTES {
        return Err(AppError::PayloadTooLarge.into());
    }
    let goal = result.goal.as_ref().map(encode).transpose()?;
    let updated_by = result.updated_by.as_ref().map(encode).transpose()?;
    tx.execute("INSERT INTO goals(session_id,revision,goal,updated_by) VALUES(?1,?2,?3,?4) ON CONFLICT(session_id) DO UPDATE SET revision=excluded.revision,goal=excluded.goal,updated_by=excluded.updated_by", params![session.to_string(),revision,goal,updated_by]).map_err(db)?;
    tx.commit().map_err(db)?;
    Ok(result)
}

// Fixed host text: it never repeats mutable Goal content or pretends to be a user request.
const CONTINUATION: &str = "Continue the current Goal under the explicitly armed bounded policy. Read the current Goal; record progress or a justified completion claim; stop when blocked.";

fn tree_idle(c: &Connection, root: SessionId) -> Result<bool> {
    let busy: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM turns t JOIN sessions s ON s.id=t.session_id
             WHERE s.root_id=?1 AND (t.state_kind='running'
             OR (s.id!=?1 AND t.state_kind='pending')))",
            [root.to_string()],
            |row| row.get(0),
        )
        .map_err(db)?;
    Ok(!busy)
}

fn root_queue_clear(c: &Connection, root: SessionId, selected: BranchId) -> Result<bool> {
    c.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM turns t JOIN items i ON i.id=t.first_item_id WHERE t.session_id=?1 AND t.state_kind='pending' AND (t.branch_id!=?2 OR json_extract(i.body,'$.submission.original_mode')!='inject' OR coalesce(json_extract(i.body,'$.source.kind'),'') NOT IN ('agent','agent_finished','request_cancelled')))",
        params![root.to_string(), selected.to_string()],
        |row| row.get(0),
    )
    .map_err(db)
}

pub(super) fn claim_goal_in(
    c: &mut Connection,
    session: SessionId,
    branch: BranchId,
    revision: u64,
    deadline: tokio::time::Instant,
) -> Result<Option<GoalClaim>> {
    if tokio::time::Instant::now() >= deadline {
        return Err(AppError::Conflict.into());
    }
    let tx = c.transaction().map_err(db)?;
    let value = get_session(&tx, session)?;
    if value.parent_id.is_some() || value.root_id != value.id {
        return Err(AppError::Forbidden.into());
    }
    if super::bots::bot_enabled(&tx, session)?.is_some() {
        return Err(AppError::Forbidden.into());
    }
    let record = read(&tx, session)?;
    if record.revision != revision
        || !matches!(
            record.goal.as_ref().map(|goal| &goal.state),
            Some(GoalState::Active)
        )
    {
        return Err(AppError::Conflict.into());
    }
    if super::dispatch::state(&tx, session)?.is_paused() {
        return Err(AppError::Conflict.into());
    }
    if value.archived || value.selected_branch_id != branch {
        return Err(AppError::Conflict.into());
    }
    if get_project(&tx, value.project_id)?.archived
        || get_project(&tx, super::workspaces::project_in(&tx, session)?)?.archived
    {
        return Err(AppError::Conflict.into());
    }
    if !tree_idle(&tx, session)? || !root_queue_clear(&tx, session, branch)? {
        return Ok(None);
    }
    // Re-check before the first mutation; transaction-local SQL must not extend a
    // grant past its deadline.
    if tokio::time::Instant::now() >= deadline {
        return Err(AppError::Conflict.into());
    }
    let input_id = ItemId::new();
    let submitted = transactions::submit_in(
        &tx,
        &transactions::SubmissionRequest {
            branch_id: branch,
            item_id: input_id,
            turn_id: TurnId::new(),
            input: Input::user(CONTINUATION),
            source: MessageSource::Goal { revision },
            mode: InputMode::Followup,
            reply_to: None,
            created_at: now(),
        },
    )?;
    let Some(assistant) =
        transactions::admit_in(&tx, branch, transactions::Admission::Resume, &now())?
    else {
        return Ok(None);
    };
    if assistant.id != submitted.turn_id {
        return Err(AppError::Conflict.into());
    }
    let input = submitted;
    // Returning Conflict drops the transaction, so an expiring grant cannot
    // leave the auto input queued for restart recovery.
    if tokio::time::Instant::now() >= deadline {
        return Err(AppError::Conflict.into());
    }
    tx.commit().map_err(db)?;
    Ok(Some((value, Arc::new(input), Arc::new(assistant))))
}

fn update_and_notify(
    store: &Store,
    c: &mut Connection,
    session: SessionId,
    expected: u64,
    action: ValidatedGoalAction,
    updated_by: Option<Reference>,
) -> Result<GoalRecord> {
    let progress = matches!(action.as_action(), GoalAction::Progress { .. });
    let source = match &updated_by {
        Some(Reference::Invocation { target }) => Some(target.turn_id),
        _ => None,
    };
    let record = update(c, session, expected, action, updated_by)?;
    store
        .goal_drivers
        .lock()
        .goal_updated(&record, source, progress);
    store.input_changes.ready.notify_one();
    Ok(record)
}

impl Store {
    pub async fn read_goal(&self, session: SessionId) -> Result<GoalRecord> {
        self.read(move |c| read(c, session)).await
    }

    pub(crate) async fn read_tool_goal(&self, context: ToolContext) -> Result<GoalRecord> {
        self.read_tool_snapshot(context, |c, owner, _| {
            check_root(&owner)?;
            read_record(c, owner.id)
        })
        .await
    }

    // Internal goal driver decisions use the serialized writer.
    pub async fn goal(&self, session: SessionId) -> Result<GoalRecord> {
        self.call(move |c| read(c, session)).await
    }

    #[cfg(test)]
    pub async fn update_goal(
        &self,
        session: SessionId,
        expected: u64,
        action: GoalAction,
        updated_by: Option<Reference>,
    ) -> Result<GoalRecord> {
        self.write_goal(session, expected, action.validate()?, updated_by, None)
            .await
    }

    pub(crate) async fn write_goal(
        &self,
        session: SessionId,
        expected: u64,
        action: ValidatedGoalAction,
        updated_by: Option<Reference>,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<GoalRecord> {
        let store = self.clone();
        self.call(move |c| {
            let _permit = permit;
            let flags = store.control.read();
            if flags.shutdown {
                return Err(AppError::Busy.into());
            }
            update_and_notify(&store, c, session, expected, action, updated_by)
        })
        .await
    }

    pub(crate) async fn write_tool_goal(
        &self,
        context: ToolContext,
        expected: u64,
        action: GoalAction,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<GoalRecord> {
        let store = self.clone();
        self.call(move |c| {
            let _permit = permit;
            let flags = store.control.read();
            let owner = super::tool_owner(c, &flags, &context)?;
            check_root(&owner)?;
            let action = action.validate()?;
            let source = Reference::Invocation {
                target: crate::operations::invocation_ref(&context),
            };
            update_and_notify(&store, c, owner.id, expected, action, Some(source))
        })
        .await
    }

    pub(crate) async fn read_goal_continuation(
        &self,
        root: SessionId,
    ) -> Result<Option<crate::GoalContinuation>> {
        self.read_goal(root).await?;
        let mut drivers = self.goal_drivers.lock();
        if drivers.expire() {
            self.input_changes.ready.notify_one();
        }
        Ok(drivers.view(root))
    }

    pub(crate) async fn disarm_goal(
        &self,
        root: SessionId,
    ) -> Result<Option<crate::GoalContinuation>> {
        let store = self.clone();
        self.call(move |c| {
            let flags = store.control.read();
            if flags.shutdown {
                return Err(AppError::Busy.into());
            }
            read(c, root)?;
            let mut drivers = store.goal_drivers.lock();
            drivers.disarm(root, crate::GoalDisarmReason::Explicit);
            store.input_changes.ready.notify_one();
            Ok(drivers.view(root))
        })
        .await
    }

    pub(crate) async fn arm_goal(
        &self,
        root: SessionId,
        revision: u64,
        policy: crate::GoalPolicy,
    ) -> Result<crate::GoalContinuation> {
        let store = self.clone();
        let clock = tokio::runtime::Handle::current();
        self.call(move |c| {
            let _entered = clock.enter();
            let flags = store.control.read();
            let record = read(c, root)?;
            let session = get_session(c, root)?;
            if super::bots::bot_enabled(c, root)?.is_some() {
                return Err(AppError::Forbidden.into());
            }
            if record.revision != revision
                || !matches!(
                    record.goal.as_ref().map(|goal| &goal.state),
                    Some(GoalState::Active)
                )
                || session.archived
                || get_project(c, session.project_id)?.archived
                || get_project(c, super::workspaces::project_in(c, root)?)?.archived
            {
                return Err(AppError::Conflict.into());
            }
            if flags.is_stopping(&session) || super::dispatch::state(c, root)?.is_paused() {
                return Err(AppError::Busy.into());
            }
            let grant = store.goal_drivers.lock().arm(
                root,
                revision,
                policy,
                session.selected_branch_id,
            )?;
            store.input_changes.ready.notify_one();
            Ok(grant)
        })
        .await
    }

    /// Admit exactly one host continuation for an explicitly armed Active Goal.
    /// Queued work or any running execution in the root tree returns `None`;
    /// Goal, branch, archive and deadline facts return `Conflict`; child and
    /// Bot roots return `Forbidden`. The caller never sees a queued orphan.
    pub async fn claim_goal(
        &self,
        session: SessionId,
        branch: BranchId,
        revision: u64,
        deadline: tokio::time::Instant,
        model: ash_core::ModelId,
    ) -> Result<Option<GoalClaim>> {
        // The Store worker has no Tokio context. Enter the caller's runtime so
        // Instant::now observes the same (possibly paused) clock as the driver.
        let clock = tokio::runtime::Handle::current();
        let store = self.clone();
        self.call(move |c| {
            let _entered = clock.enter();
            if store.goal_drivers.lock().candidate(session) != Some((revision, branch, deadline)) {
                return Ok(None);
            }
            if get_session(c, session)?.config.model != model {
                store.goal_drivers.lock().wake();
                store.input_changes.ready.notify_one();
                return Ok(None);
            }
            claim_goal_in(c, session, branch, revision, deadline)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::StartPermission;
    use crate::{goals::GoalState, tests::store_root};
    use ash_core::{
        Input, InvocationRef, ItemBody, ItemId, ItemRef, MessageContent, TurnResult, Usage,
    };

    fn text_item(session: SessionId, turn: TurnId, text: &str) -> Item {
        Item {
            id: ItemId::new(),
            session_id: session,
            turn_id: turn,
            position: 1,
            body: ItemBody::Message {
                source: MessageSource::Assistant,
                content: vec![MessageContent::Text { text: text.into() }],
                submission: None,
                reply_to: None,
            },
            provider: None,
        }
    }
    async fn accept(store: &Store, turn: TurnId, items: Vec<Item>) {
        store
            .confirm(
                turn,
                transactions::Confirmation {
                    expected_next_position: 1,
                    items,
                    consume: vec![],
                    accept_initial: true,
                    usage: Usage::default(),
                },
                std::collections::HashSet::new(),
            )
            .await
            .unwrap();
    }
    async fn armed_store(directory: &std::path::Path) -> (Store, Session, u64) {
        let store = Store::open(directory).await.unwrap();
        let owner = store_root(&store, directory).await;
        store
            .update_goal(
                owner,
                0,
                GoalAction::Create {
                    content: "bounded work".into(),
                },
                None,
            )
            .await
            .unwrap();
        let record = store
            .update_goal(owner, 1, GoalAction::Activate {}, None)
            .await
            .unwrap();
        let session = store.session(owner).await.unwrap();
        (store, session, record.revision)
    }

    async fn message_count(store: &Store) -> i64 {
        store
            .call(|c| {
                c.query_row("SELECT count(*) FROM turns", [], |row| row.get(0))
                    .map_err(db)
            })
            .await
            .unwrap()
    }

    async fn claim(
        store: &Store,
        session: SessionId,
        branch: BranchId,
        revision: u64,
        deadline: tokio::time::Instant,
    ) -> Result<Option<GoalClaim>> {
        let clock = tokio::runtime::Handle::current();
        store
            .call(move |c| {
                let _entered = clock.enter();
                claim_goal_in(c, session, branch, revision, deadline)
            })
            .await
    }

    #[tokio::test]
    async fn tool_goal_write_checks_live_context_before_committing() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let owner = store_root(&store, directory.path()).await;
        let branch = store.session(owner).await.unwrap().selected_branch_id;
        store
            .send_mode(
                branch,
                ItemId::new(),
                Input::user("task"),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        let (_, execution) = store
            .claim_authorized(branch, StartPermission::Queued)
            .await
            .unwrap()
            .unwrap();
        let cancellation = store.execution_cancellation(execution.id);
        let context = ToolContext {
            session_id: owner,
            turn_id: execution.id,
            part_id: ash_core::PartId::new(),
            cancellation: cancellation.clone(),
            deadline: None,
        };
        let permits = Arc::new(tokio::sync::Semaphore::new(2));
        let permit = permits.clone().acquire_owned().await.unwrap();
        let record = store
            .write_tool_goal(
                context.clone(),
                0,
                GoalAction::Create {
                    content: "task".into(),
                },
                Some(permit),
            )
            .await
            .unwrap();
        assert_eq!(
            record.updated_by,
            Some(Reference::Invocation {
                target: crate::operations::invocation_ref(&context)
            })
        );
        cancellation.cancel();
        let permit = permits.acquire_owned().await.unwrap();
        assert!(matches!(
            store
                .write_tool_goal(context, 1, GoalAction::Clear {}, Some(permit))
                .await,
            Err(ash_core::AshError::Cancelled)
        ));
        assert_eq!(store.goal(owner).await.unwrap(), record);
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn goal_claim_checks_before_enqueue_and_rolls_back_a_failed_assistant_insert() {
        let directory = tempfile::tempdir().unwrap();
        let (store, session, revision) = armed_store(directory.path()).await;
        let deadline = || tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        for (branch, goal_revision) in [
            (session.selected_branch_id, revision - 1),
            (BranchId::new(), revision),
        ] {
            assert!(matches!(
                claim(&store, session.id, branch, goal_revision, deadline()).await,
                Err(ash_core::AshError::App(AppError::Conflict))
            ));
        }
        assert_eq!(message_count(&store).await, 0);
        assert_eq!(store.session(session.id).await.unwrap(), session);
        let human = ItemId::new();
        store
            .send_mode(
                session.selected_branch_id,
                human,
                Input::user("human inject first"),
                None,
                None,
                InputMode::Inject,
            )
            .await
            .unwrap();
        let before = store.session(session.id).await.unwrap();
        assert!(claim(
            &store,
            session.id,
            session.selected_branch_id,
            revision,
            deadline()
        )
        .await
        .unwrap()
        .is_none());
        assert_eq!(message_count(&store).await, 1);
        assert_eq!(store.session(session.id).await.unwrap(), before);
        store.withdraw(session.id, human).await.unwrap();
        store.call(|c| c.execute_batch("CREATE TRIGGER reject_goal_claim BEFORE UPDATE OF state ON turns WHEN json_extract(NEW.state,'$.kind')='running' BEGIN SELECT RAISE(ABORT,'injected Goal claim failure'); END;").map_err(db)).await.unwrap();
        let before = store.session(session.id).await.unwrap();
        let failed = claim(
            &store,
            session.id,
            session.selected_branch_id,
            revision,
            deadline(),
        )
        .await;
        assert!(matches!(failed, Err(ash_core::AshError::Storage(_))));
        assert_eq!(
            message_count(&store).await,
            1,
            "the automatic input must roll back with its assistant"
        );
        assert_eq!(store.session(session.id).await.unwrap(), before);
        store
            .call(|c| {
                c.execute_batch("DROP TRIGGER reject_goal_claim")
                    .map_err(db)
            })
            .await
            .unwrap();
        let (_, input, assistant) = claim(
            &store,
            session.id,
            session.selected_branch_id,
            revision,
            deadline(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            matches!(&input.body,ItemBody::Message {source:MessageSource::Goal {revision:actual},..} if *actual==revision)
        );
        assert_eq!(input.turn_id, assistant.id);
        assert!(matches!(assistant.state, TurnState::Running { .. }));
        assert_eq!(message_count(&store).await, 2);
        assert_eq!(store.queued_count(session.id).await.unwrap(), 0);
        store.close().await.unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        assert!(
            matches!(&store.item(input.id).await.unwrap().body,ItemBody::Message {source:MessageSource::Goal {revision:actual},..} if *actual==revision)
        );
        assert!(matches!(
            store.turn(assistant.id).await.unwrap().state,
            TurnState::Finished {
                result: TurnResult::Interrupted,
                ..
            }
        ));
        assert_eq!(
            store.queued_count(session.id).await.unwrap(),
            0,
            "recovery cannot requeue a Goal continuation"
        );
        store.close().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_goal_grant_expiring_in_the_store_queue_cannot_leave_an_automatic_input() {
        let directory = tempfile::tempdir().unwrap();
        let (store, session, revision) = armed_store(directory.path()).await;
        let (entered, ready) = tokio::sync::oneshot::channel();
        let (release, held) = std::sync::mpsc::channel();
        let worker = store.clone();
        let blocking = tokio::spawn(async move {
            worker
                .call(move |_| {
                    let _ = entered.send(());
                    held.recv().map_err(db)?;
                    Ok(())
                })
                .await
                .unwrap();
        });
        ready.await.unwrap();
        {
            let claim = claim(
                &store,
                session.id,
                session.selected_branch_id,
                revision,
                tokio::time::Instant::now() + std::time::Duration::from_secs(1),
            );
            tokio::pin!(claim);
            assert!(futures::poll!(&mut claim).is_pending());
            tokio::time::advance(std::time::Duration::from_secs(2)).await;
            release.send(()).unwrap();
            assert!(matches!(
                claim.await,
                Err(ash_core::AshError::App(AppError::Conflict))
            ));
        }
        blocking.await.unwrap();
        assert_eq!(message_count(&store).await, 0);
        assert_eq!(store.session(session.id).await.unwrap(), session);
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn goal_revision_survives_clear_restart_and_stale_writes_without_changing_session_facts()
    {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let owner = store_root(&store, directory.path()).await;
        let original = store.session(owner).await.unwrap();
        assert_eq!(store.goal(owner).await.unwrap().revision, 0);
        let created = store
            .update_goal(
                owner,
                0,
                GoalAction::Create {
                    content: "  measurable task  ".into(),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(created.revision, 1);
        assert_eq!(created.goal.as_ref().unwrap().content, "measurable task");
        assert_eq!(created.goal.as_ref().unwrap().state, GoalState::Paused);
        assert!(matches!(
            store
                .update_goal(owner, 0, GoalAction::Activate {}, None)
                .await,
            Err(ash_core::AshError::App(AppError::Conflict))
        ));
        let active = store
            .update_goal(owner, 1, GoalAction::Activate {}, None)
            .await
            .unwrap();
        assert_eq!(active.goal.unwrap().state, GoalState::Active);
        let cleared = store
            .update_goal(owner, 2, GoalAction::Clear {}, None)
            .await
            .unwrap();
        assert_eq!(cleared.revision, 3);
        assert!(cleared.goal.is_none());
        assert!(matches!(
            store
                .update_goal(owner, 3, GoalAction::Clear {}, None)
                .await,
            Err(ash_core::AshError::App(AppError::Conflict))
        ));
        assert_eq!(store.session(owner).await.unwrap(), original);
        store.close().await.unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        assert_eq!(store.goal(owner).await.unwrap(), cleared);
        let recreated = store
            .update_goal(
                owner,
                3,
                GoalAction::Create {
                    content: "new goal".into(),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(recreated.revision, 4);
        assert!(recreated.updated_by.is_none());
        store.delete_session(owner).await.unwrap();
        assert!(matches!(
            store.goal(owner).await,
            Err(ash_core::AshError::App(AppError::NotFound))
        ));
        let count = store
            .call(|c| {
                c.query_row("SELECT count(*) FROM goals", [], |row| row.get::<_, i64>(0))
                    .map_err(db)
            })
            .await
            .unwrap();
        assert_eq!(count, 0);
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn edits_reset_changed_goals_and_text_limits_reject_without_advancing_the_revision() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let owner = store_root(&store, directory.path()).await;
        store
            .update_goal(
                owner,
                0,
                GoalAction::Create {
                    content: "first".into(),
                },
                None,
            )
            .await
            .unwrap();
        store
            .update_goal(
                owner,
                1,
                GoalAction::Progress {
                    progress: "partial evidence".into(),
                },
                None,
            )
            .await
            .unwrap();
        store
            .update_goal(
                owner,
                2,
                GoalAction::Block {
                    reason: "dependency unavailable".into(),
                },
                None,
            )
            .await
            .unwrap();
        let same = store
            .update_goal(
                owner,
                3,
                GoalAction::Edit {
                    content: " first ".into(),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(same.goal.as_ref().unwrap().progress, "partial evidence");
        assert!(matches!(
            same.goal.as_ref().unwrap().state,
            GoalState::Blocked { .. }
        ));
        let changed = store
            .update_goal(
                owner,
                4,
                GoalAction::Edit {
                    content: "second".into(),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(changed.goal.as_ref().unwrap().progress, "");
        assert_eq!(changed.goal.as_ref().unwrap().state, GoalState::Paused);
        for action in [
            GoalAction::Edit {
                content: " ".into(),
            },
            GoalAction::Block { reason: "".into() },
            GoalAction::Complete {
                claim: " ".into(),
                evidence: vec![],
            },
        ] {
            assert!(matches!(
                store.update_goal(owner, 5, action, None).await,
                Err(ash_core::AshError::Config(_))
            ));
        }
        for action in [
            GoalAction::Edit {
                content: "x".repeat(16385),
            },
            GoalAction::Progress {
                progress: "界".repeat(1400),
            },
            GoalAction::Complete {
                claim: "claim".into(),
                evidence: vec![
                    Reference::Item {
                        target: ItemRef {
                            session_id: owner,
                            item_id: ItemId::new(),
                            content_index: None
                        }
                    };
                    17
                ],
            },
        ] {
            assert!(matches!(
                store.update_goal(owner, 5, action, None).await,
                Err(ash_core::AshError::App(AppError::PayloadTooLarge))
            ));
        }
        assert_eq!(store.goal(owner).await.unwrap(), changed);
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn serialized_record_limit_rejects_escaped_text_and_combined_fields_without_mutation() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let owner = store_root(&store, directory.path()).await;
        let empty = store.goal(owner).await.unwrap();
        assert!(matches!(
            store
                .update_goal(
                    owner,
                    0,
                    GoalAction::Create {
                        content: "\u{1}".repeat(16 * 1024),
                    },
                    None
                )
                .await,
            Err(ash_core::AshError::App(AppError::PayloadTooLarge))
        ));
        assert_eq!(store.goal(owner).await.unwrap(), empty);
        let created = store
            .update_goal(
                owner,
                0,
                GoalAction::Create {
                    content: "x".repeat(16 * 1024),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(created.goal.as_ref().unwrap().content.len(), 16 * 1024);
        let progressed = store
            .update_goal(
                owner,
                1,
                GoalAction::Progress {
                    progress: "\u{1}".repeat(4 * 1024),
                },
                None,
            )
            .await
            .unwrap();
        assert!(matches!(
            store
                .update_goal(
                    owner,
                    2,
                    GoalAction::Complete {
                        claim: "\u{1}".repeat(4 * 1024),
                        evidence: vec![],
                    },
                    None
                )
                .await,
            Err(ash_core::AshError::App(AppError::PayloadTooLarge))
        ));
        assert_eq!(store.goal(owner).await.unwrap(), progressed);
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn exact_serialized_limit_includes_revision_evidence_and_tool_source_envelope() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let owner = store_root(&store, directory.path()).await;
        let branch = store.session(owner).await.unwrap().selected_branch_id;
        let input = ItemId::new();
        store
            .send_mode(
                branch,
                input,
                "confirmed source".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        let (_, execution) = store
            .claim_authorized(branch, StartPermission::Queued)
            .await
            .unwrap()
            .unwrap();
        accept(&store, execution.id, vec![]).await;
        let mut candidate = GoalRecord {
            session_id: owner,
            revision: 1,
            updated_by: None,
            goal: Some(crate::goals::Goal {
                content: "\u{1}".repeat(10_000),
                progress: String::new(),
                state: GoalState::Paused,
            }),
        };
        let padding = GOAL_BYTES - serde_json::to_vec(&candidate).unwrap().len();
        let goal = candidate.goal.as_mut().unwrap();
        goal.content.push_str(&"x".repeat(padding));
        assert!(goal.content.len() <= 16 * 1024);
        let content = goal.content.clone();
        assert_eq!(serde_json::to_vec(&candidate).unwrap().len(), GOAL_BYTES);
        let accepted = store
            .update_goal(owner, 0, GoalAction::Create { content }, None)
            .await
            .unwrap();
        assert_eq!(accepted, candidate);
        let source = Reference::Invocation {
            target: InvocationRef {
                session_id: owner,
                turn_id: execution.id,
                tool_item_id: ItemId::new(),
            },
        };
        assert!(matches!(
            store
                .update_goal(owner, 1, GoalAction::Pause {}, Some(source))
                .await,
            Err(ash_core::AshError::App(AppError::PayloadTooLarge))
        ));
        assert_eq!(store.goal(owner).await.unwrap(), accepted);
        let evidence = Reference::Item {
            target: ItemRef {
                session_id: owner,
                item_id: input,
                content_index: None,
            },
        };
        assert!(matches!(
            store
                .update_goal(
                    owner,
                    1,
                    GoalAction::Complete {
                        claim: "source-attributed claim".into(),
                        evidence: vec![evidence; 16],
                    },
                    None
                )
                .await,
            Err(ash_core::AshError::App(AppError::PayloadTooLarge))
        ));
        assert_eq!(store.goal(owner).await.unwrap(), accepted);
        // The tenth revision adds one encoded byte even when Goal facts stay identical.
        for revision in 1..9 {
            store
                .update_goal(owner, revision, GoalAction::Pause {}, None)
                .await
                .unwrap();
        }
        let ninth = store.goal(owner).await.unwrap();
        assert_eq!(ninth.revision, 9);
        assert!(matches!(
            store
                .update_goal(owner, 9, GoalAction::Pause {}, None)
                .await,
            Err(ash_core::AshError::App(AppError::PayloadTooLarge))
        ));
        assert_eq!(store.goal(owner).await.unwrap(), ninth);
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn children_cannot_own_goals_but_their_confirmed_evidence_can_support_the_root_claim() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let owner = store_root(&store, directory.path()).await;
        let mut child = store.session(owner).await.unwrap();
        child.id = SessionId::new();
        child.parent_id = Some(owner);
        child.selected_branch_id = ash_core::BranchId::new();
        store.create_session(child.clone()).await.unwrap();
        assert!(matches!(
            store.goal(child.id).await,
            Err(ash_core::AshError::App(AppError::Forbidden))
        ));
        assert!(matches!(
            store
                .update_goal(
                    child.id,
                    0,
                    GoalAction::Create {
                        content: "not a root".into()
                    },
                    None
                )
                .await,
            Err(ash_core::AshError::App(AppError::Forbidden))
        ));
        let input = ItemId::new();
        store
            .send_mode(
                child.selected_branch_id,
                input,
                "child task".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        let (_, running) = store
            .claim_authorized(child.selected_branch_id, StartPermission::Queued)
            .await
            .unwrap()
            .unwrap();
        let fact = text_item(child.id, running.id, "child confirmed a fact");
        accept(&store, running.id, vec![fact.clone()]).await;
        store
            .update_goal(
                owner,
                0,
                GoalAction::Create {
                    content: "root task".into(),
                },
                None,
            )
            .await
            .unwrap();
        let accepted = store
            .update_goal(
                owner,
                1,
                GoalAction::Complete {
                    claim: "parent claims completion".into(),
                    evidence: vec![Reference::Item {
                        target: ItemRef {
                            session_id: child.id,
                            item_id: fact.id,
                            content_index: None,
                        },
                    }],
                },
                None,
            )
            .await
            .unwrap();
        assert!(matches!(
            accepted.goal.unwrap().state,
            GoalState::Completed { .. }
        ));
        // A real message id does not authorize a forged reference session id.
        assert!(matches!(
            store
                .update_goal(
                    owner,
                    2,
                    GoalAction::Complete {
                        claim: "forged source".into(),
                        evidence: vec![Reference::Item {
                            target: ItemRef {
                                session_id: owner,
                                item_id: fact.id,
                                content_index: None
                            }
                        }]
                    },
                    None
                )
                .await,
            Err(ash_core::AshError::App(AppError::Forbidden))
        ));
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn evidence_requires_confirmed_messages_in_the_root_control_domain_and_real_parts() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let owner = store_root(&store, directory.path()).await;
        let branch = store.session(owner).await.unwrap().selected_branch_id;
        let input = ItemId::new();
        store
            .send_mode(
                branch,
                input,
                Input::user("accepted request"),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        store
            .update_goal(
                owner,
                0,
                GoalAction::Create {
                    content: "goal".into(),
                },
                None,
            )
            .await
            .unwrap();
        let complete = |reference| GoalAction::Complete {
            claim: "source claims success".into(),
            evidence: vec![reference],
        };
        let reference = Reference::Item {
            target: ItemRef {
                session_id: owner,
                item_id: input,
                content_index: None,
            },
        };
        assert!(matches!(
            store
                .update_goal(owner, 1, complete(reference.clone()), None)
                .await,
            Err(ash_core::AshError::App(AppError::Conflict))
        ));
        let (_, execution) = store
            .claim_authorized(branch, StartPermission::Queued)
            .await
            .unwrap()
            .unwrap();
        accept(&store, execution.id, vec![]).await;
        let part = text_item(owner, execution.id, "confirmed tool-independent evidence");
        accept(&store, execution.id, vec![part.clone()]).await;
        let unconfirmed = Reference::Item {
            target: ItemRef {
                session_id: owner,
                item_id: ItemId::new(),
                content_index: None,
            },
        };
        assert!(matches!(
            store
                .update_goal(owner, 1, complete(unconfirmed), None)
                .await,
            Err(ash_core::AshError::App(AppError::NotFound))
        ));
        let source = Reference::Invocation {
            target: InvocationRef {
                session_id: owner,
                turn_id: execution.id,
                tool_item_id: ItemId::new(),
            },
        };
        assert!(matches!(
            store
                .update_goal(owner, 1, complete(source.clone()), None)
                .await,
            Err(ash_core::AshError::App(AppError::Forbidden))
        ));
        let fact = Reference::Item {
            target: ItemRef {
                session_id: owner,
                item_id: part.id,
                content_index: None,
            },
        };
        let completed = store
            .update_goal(owner, 1, complete(fact), Some(source.clone()))
            .await
            .unwrap();
        assert_eq!(completed.updated_by, Some(source));
        assert!(matches!(
            completed.goal.unwrap().state,
            GoalState::Completed { .. }
        ));
        let other = store_root(&store, directory.path()).await;
        assert!(matches!(
            store
                .update_goal(
                    owner,
                    2,
                    complete(Reference::Item {
                        target: ItemRef {
                            session_id: other,
                            item_id: input,
                            content_index: None
                        }
                    }),
                    None
                )
                .await,
            Err(ash_core::AshError::App(AppError::Forbidden))
        ));
        store.close().await.unwrap();
    }
}
