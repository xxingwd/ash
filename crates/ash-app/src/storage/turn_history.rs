//! Traversal and branching over canonical Turn/Item facts.
use super::*;
use ash_core::{ProviderBoundary, SessionId};
use serde_json::Value;

/// Read only Turn state and cursor positions; no Item body or image is loaded.
fn path(
    c: &Connection,
    selected: &TurnBranch,
    current: Option<TurnId>,
) -> Result<Vec<(Turn, Option<i64>)>> {
    let head = if let Some(id) = current {
        let turn = get_turn(c, id)?;
        if turn.session_id != selected.session_id
            || turn.branch_id != selected.id
            || !matches!(turn.state, TurnState::Running { .. })
            || selected.head != Some(TurnHead::Running { turn_id: id })
        {
            return Err(AppError::Conflict.into());
        }
        Some((id, None, false))
    } else {
        match selected.head {
            None => None,
            Some(TurnHead::Running { turn_id }) => Some((turn_id, None, false)),
            Some(TurnHead::Fixed {
                cursor: TurnCursor::EndOfTurn { turn_id },
            }) => Some((turn_id, None, true)),
            Some(TurnHead::Fixed {
                cursor: TurnCursor::ThroughItem { turn_id, item_id },
            }) => Some((turn_id, Some(item_id), false)),
        }
    };
    let mut next = head;
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    while let Some((id, last, fixed_end)) = next {
        if !seen.insert(id) {
            return Err(AppError::Conflict.into());
        }
        let turn = get_turn(c, id)?;
        if turn.session_id != selected.session_id
            || (fixed_end && !matches!(turn.state, TurnState::Finished { .. }))
        {
            return Err(AppError::Conflict.into());
        }
        let parent = match &turn.state {
            TurnState::Running { parent, .. } | TurnState::Finished { parent, .. } => *parent,
            _ => return Err(AppError::Conflict.into()),
        };
        let limit = last
            .map(|item_id| {
                c.query_row(
                    "SELECT position FROM items WHERE id=?1 AND turn_id=?2",
                    params![item_id.to_string(), id.to_string()],
                    |row| row.get::<_, i64>(0),
                )
                .optional()
                .map_err(db)?
                .ok_or_else(|| AshError::from(AppError::Conflict))
            })
            .transpose()?;
        result.push((turn, limit));
        next = parent.map(|cursor| match cursor {
            TurnCursor::EndOfTurn { turn_id } => (turn_id, None, true),
            TurnCursor::ThroughItem { turn_id, item_id } => (turn_id, Some(item_id), false),
        });
    }
    result.reverse();
    Ok(result)
}

/// Prove a fixed endpoint is on the selected path using positions, without payload reads.
pub fn cursor_visible(c: &Connection, selected: &TurnBranch, cursor: TurnCursor) -> Result<bool> {
    let (target, position) = match cursor {
        TurnCursor::EndOfTurn { turn_id } => (turn_id, None),
        TurnCursor::ThroughItem { turn_id, item_id } => {
            let position: Option<i64> = c
                .query_row(
                    "SELECT position FROM items WHERE id=?1 AND turn_id=?2",
                    params![item_id.to_string(), turn_id.to_string()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(db)?;
            let Some(position) = position else {
                return Ok(false);
            };
            (turn_id, Some(position))
        }
    };
    for (turn, limit) in path(c, selected, None)? {
        if turn.id == target {
            return Ok(match position {
                Some(position) => limit.is_none_or(|last| position <= last),
                None => limit.is_none() && matches!(turn.state, TurnState::Finished { .. }),
            });
        }
    }
    Ok(false)
}

/// Follow a branch's selected history without manufacturing preserved executions.
/// Provider data is projected away where it cannot be reused; stored items are unchanged.
pub fn history(
    c: &Connection,
    selected: &TurnBranch,
    current: Option<TurnId>,
) -> Result<Vec<(Turn, Vec<Item>)>> {
    let path = path(c, selected, current)?;
    let mut history = Vec::with_capacity(path.len());
    for (turn, limit) in path {
        let ids: Vec<ItemId> = query(c, "SELECT id FROM items WHERE turn_id=?1 AND (?2 IS NULL OR position<=?2) ORDER BY position", params![turn.id.to_string(), limit], |row| id(row,"id"))?;
        let values = ids
            .into_iter()
            .map(|id| get_item(c, id))
            .collect::<Result<Vec<_>>>()?;
        history.push((turn, values));
    }
    let mut before_floor = selected.provider_floor.is_some();
    for (turn, values) in &mut history {
        for item in values {
            let floor_here = matches!(selected.provider_floor, Some(ProviderBoundary::ThroughItem {turn_id,item_id}) if turn_id == turn.id && item_id == item.id);
            if before_floor || turn.branch_id != selected.id {
                item.provider = None;
            }
            if floor_here {
                before_floor = false;
            }
        }
        if matches!(selected.provider_floor, Some(ProviderBoundary::ThroughTurn {turn_id}) if turn_id == turn.id)
        {
            before_floor = false;
        }
    }
    if before_floor {
        return Err(AppError::Conflict.into());
    }
    let mut before_summary = false;
    for (_, values) in history.iter_mut().rev() {
        for item in values.iter_mut().rev() {
            before_summary |= matches!(
                item.body,
                ItemBody::Summary {
                    progress: ItemSummary::Finished { .. }
                }
            );
            if before_summary {
                item.provider = None;
            }
        }
    }
    Ok(history)
}

/// Create a selected branch at a proven fixed endpoint of the current selected path.
/// Runtime must stop an active turn before calling this function.
pub fn fork(
    c: &mut Connection,
    session: SessionId,
    new_id: BranchId,
    after: Option<TurnCursor>,
    request: Value,
) -> Result<TurnBranch> {
    let tx = transaction(c)?;
    let result = fork_in(&tx, session, new_id, after, request)?;
    tx.commit().map_err(db)?;
    Ok(result)
}

/// Branch in an existing transaction, for atomic edit and regeneration.
pub fn fork_in(
    tx: &Transaction<'_>,
    session: SessionId,
    new_id: BranchId,
    after: Option<TurnCursor>,
    request: Value,
) -> Result<TurnBranch> {
    match branch(tx, new_id) {
        Ok(existing) => {
            if existing.session_id != session
                || existing.fork != after
                || existing.request != request
            {
                return Err(AppError::Conflict.into());
            }
            return Ok(existing);
        }
        Err(AshError::App(AppError::NotFound)) => {}
        Err(error) => return Err(error),
    }
    let selected: BranchId = tx
        .query_row(
            "SELECT selected_branch_id FROM sessions WHERE id=?1",
            [session.to_string()],
            |row| id(row, "selected_branch_id"),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    let source = branch(tx, selected)?;
    writable(tx, &source)?;
    let active: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM turns WHERE session_id=?1 AND state_kind='running')",
            [session.to_string()],
            |row| row.get(0),
        )
        .map_err(db)?;
    if active {
        return Err(AppError::Busy.into());
    }
    if let Some(cursor) = after {
        let valid = cursor_visible(tx, &source, cursor)?;
        if !valid {
            return Err(AppError::Conflict.into());
        }
    }
    let head = after.map(|cursor| TurnHead::Fixed { cursor });
    tx.execute("INSERT INTO branches(id,session_id,fork,head,request,provider_floor,next_queue) VALUES(?1,?2,?3,?4,?5,NULL,1)", params![new_id.to_string(),session.to_string(),after.as_ref().map(encode).transpose()?,head.as_ref().map(encode).transpose()?,encode(&request)?]).map_err(db)?;
    super::super::branch_order::refresh_in(tx, new_id)?;
    tx.execute(
        "UPDATE sessions SET selected_branch_id=?2,revision=revision+1 WHERE id=?1",
        params![session.to_string(), new_id.to_string()],
    )
    .map_err(db)?;
    Ok(TurnBranch {
        id: new_id,
        session_id: session,
        fork: after,
        head,
        request,
        provider_floor: None,
        next_queue: QueueOrder(1),
    })
}

/// Seal interrupted executions without retrying inputs or granting execution permission.
pub fn recover(c: &mut Connection, at: &str) -> Result<usize> {
    let tx = transaction(c)?;
    let count = recover_in(&tx, at)?;
    tx.commit().map_err(db)?;
    Ok(count)
}

/// Recover within the caller-owned transaction, alongside required lifecycle reports.
pub fn recover_in(tx: &Transaction<'_>, at: &str) -> Result<usize> {
    let ids: Vec<TurnId> = query(
        tx,
        "SELECT id FROM turns WHERE state_kind='running' ORDER BY id",
        [],
        |row| id(row, "id"),
    )?;
    for id in &ids {
        let mut turn = get_turn(tx, *id)?;
        let TurnState::Running {
            execution,
            parent,
            started_at,
            usage,
            consumed_through,
        } = &turn.state
        else {
            return Err(AppError::Conflict.into());
        };
        let end = at.max(started_at.as_str()).to_owned();
        turn.state = TurnState::Finished {
            execution: *execution,
            parent: *parent,
            started_at: started_at.clone(),
            finished_at: end,
            result: TurnResult::Interrupted,
            usage: *usage,
            consumed_through: *consumed_through,
        };
        set_state(tx, &turn)?;
        let changed = tx.execute("UPDATE branches SET head=?2 WHERE id=?1 AND head_kind='running' AND head_turn_id=?3", params![turn.branch_id.to_string(),encode(&TurnHead::Fixed {cursor:TurnCursor::EndOfTurn {turn_id:turn.id}})?,turn.id.to_string()]).map_err(db)?;
        if changed != 1 {
            return Err(AppError::Conflict.into());
        }
        tx.execute(
            "UPDATE sessions SET revision=revision+1 WHERE id=?1",
            [turn.session_id.to_string()],
        )
        .map_err(db)?;
    }
    Ok(ids.len())
}

/// Identity mapping for an independent session copy. No execution grants are copied.
#[derive(Debug)]
pub struct CopyMap {
    pub source: SessionId,
    pub destination: SessionId,
    pub branches: std::collections::HashMap<BranchId, BranchId>,
    pub turns: std::collections::HashMap<TurnId, TurnId>,
    pub items: std::collections::HashMap<ItemId, ItemId>,
}

impl CopyMap {
    fn turn(&self, id: TurnId) -> Result<TurnId> {
        self.turns
            .get(&id)
            .copied()
            .ok_or_else(|| AppError::Conflict.into())
    }
    fn item(&self, id: ItemId) -> Result<ItemId> {
        self.items
            .get(&id)
            .copied()
            .ok_or_else(|| AppError::Conflict.into())
    }
    fn cursor(&self, value: TurnCursor) -> Result<TurnCursor> {
        Ok(match value {
            TurnCursor::EndOfTurn { turn_id } => TurnCursor::EndOfTurn {
                turn_id: self.turn(turn_id)?,
            },
            TurnCursor::ThroughItem { turn_id, item_id } => TurnCursor::ThroughItem {
                turn_id: self.turn(turn_id)?,
                item_id: self.item(item_id)?,
            },
        })
    }
    /// Remap internal references while retaining external provenance unchanged.
    pub fn reference(&self, value: &mut Reference) -> Result<()> {
        match value {
            Reference::Turn { target } if target.session_id == self.source => {
                target.session_id = self.destination;
                target.turn_id = self.turn(target.turn_id)?;
            }
            Reference::Item { target } if target.session_id == self.source => {
                target.session_id = self.destination;
                target.item_id = self.item(target.item_id)?;
            }
            Reference::Slice { session_id, cursor } if *session_id == self.source => {
                *session_id = self.destination;
                *cursor = self.cursor(*cursor)?;
            }
            Reference::Selection { session_id, items } if *session_id == self.source => {
                *session_id = self.destination;
                for id in items {
                    *id = self.item(*id)?;
                }
            }
            Reference::Invocation { target } if target.session_id == self.source => {
                target.session_id = self.destination;
                target.turn_id = self.turn(target.turn_id)?;
                target.tool_item_id = match self.items.get(&target.tool_item_id) {
                    Some(id) => *id,
                    None => uuid::Uuid::new_v5(
                        &uuid::Uuid::from(self.destination),
                        format!("ash.copy.invocation/{}", target.tool_item_id).as_bytes(),
                    )
                    .into(),
                };
            }
            _ => {}
        }
        Ok(())
    }
}

/// Copy canonical history into a caller-created destination in the same transaction.
/// The destination's session row must already exist; all foreign keys are deferred by caller.
pub fn copy_in(tx: &Transaction<'_>, source: SessionId, destination: &Session) -> Result<CopyMap> {
    if source == destination.id
        || destination.parent_id.is_some()
        || destination.root_id != destination.id
    {
        return Err(AppError::Conflict.into());
    }
    let active: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM turns WHERE session_id=?1 AND state_kind='running')",
            [source.to_string()],
            |r| r.get(0),
        )
        .map_err(db)?;
    if active {
        return Err(AppError::Busy.into());
    }
    let source_selected: BranchId = tx
        .query_row(
            "SELECT selected_branch_id FROM sessions WHERE id=?1",
            [source.to_string()],
            |r| id(r, "selected_branch_id"),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    let branches: Vec<BranchId> = query(
        tx,
        "SELECT id FROM branches WHERE session_id=?1 ORDER BY id",
        [source.to_string()],
        |r| id(r, "id"),
    )?;
    let turns_ids: Vec<TurnId> = query(
        tx,
        "SELECT id FROM turns WHERE session_id=?1 ORDER BY id",
        [source.to_string()],
        |r| id(r, "id"),
    )?;
    let item_ids: Vec<ItemId> = query(
        tx,
        "SELECT id FROM items WHERE session_id=?1 ORDER BY id",
        [source.to_string()],
        |r| id(r, "id"),
    )?;
    let map = CopyMap {
        source,
        destination: destination.id,
        branches: branches.iter().map(|id| (*id, BranchId::new())).collect(),
        turns: turns_ids.iter().map(|id| (*id, TurnId::new())).collect(),
        items: item_ids.iter().map(|id| (*id, ItemId::new())).collect(),
    };
    let selected = *map
        .branches
        .get(&source_selected)
        .ok_or(AppError::Conflict)?;
    tx.execute(
        "UPDATE sessions SET selected_branch_id=?2 WHERE id=?1",
        params![destination.id.to_string(), selected.to_string()],
    )
    .map_err(db)?;
    for id in branches {
        let mut b = branch(tx, id)?;
        b.id = map.branches[&id];
        b.session_id = destination.id;
        b.fork = b.fork.map(|v| map.cursor(v)).transpose()?;
        b.head = b
            .head
            .map(|head| match head {
                TurnHead::Fixed { cursor } => Ok::<TurnHead, AshError>(TurnHead::Fixed {
                    cursor: map.cursor(cursor)?,
                }),
                TurnHead::Running { .. } => Err(AppError::Conflict.into()),
            })
            .transpose()?;
        b.provider_floor = None;
        b.request = serde_json::json!({"kind":"root"});
        tx.execute("INSERT INTO branches(id,session_id,fork,head,request,provider_floor,next_queue) VALUES(?1,?2,?3,?4,?5,NULL,?6)",params![b.id.to_string(),b.session_id.to_string(),b.fork.as_ref().map(encode).transpose()?,b.head.as_ref().map(encode).transpose()?,encode(&b.request)?,integer(b.next_queue.0)?]).map_err(db)?;
    }
    for id in turns_ids {
        let mut t = get_turn(tx, id)?;
        t.id = map.turn(id)?;
        t.session_id = destination.id;
        t.branch_id = *map.branches.get(&t.branch_id).ok_or(AppError::Conflict)?;
        match &mut t.state {
            TurnState::Pending { first_item } | TurnState::Withdrawn { first_item, .. } => {
                *first_item = map.item(*first_item)?
            }
            TurnState::Finished {
                parent,
                consumed_through,
                ..
            } => {
                *parent = parent.map(|v| map.cursor(v)).transpose()?;
                *consumed_through = consumed_through.map(|id| map.item(id)).transpose()?;
            }
            TurnState::Running { .. } => return Err(AppError::Conflict.into()),
        }
        tx.execute(
            "INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,?4,?5)",
            params![
                t.id.to_string(),
                t.session_id.to_string(),
                t.branch_id.to_string(),
                t.created_at,
                encode(&t.state)?
            ],
        )
        .map_err(db)?;
    }
    for id in item_ids {
        let mut item = get_item(tx, id)?;
        item.id = map.item(id)?;
        item.session_id = destination.id;
        item.turn_id = map.turn(item.turn_id)?;
        item.provider = None;
        match &mut item.body {
            ItemBody::Message {
                source: message_source,
                submission,
                reply_to,
                ..
            } => {
                if let Some(submission) = submission {
                    submission.original_branch_id = *map
                        .branches
                        .get(&submission.original_branch_id)
                        .ok_or(AppError::Conflict)?;
                }
                if let Some(reference) = reply_to {
                    map.reference(reference)?;
                }
                match message_source {
                    MessageSource::Agent { source }
                    | MessageSource::RequestCancelled { request: source } => {
                        map.reference(source)?
                    }
                    MessageSource::AgentFinished { execution, .. }
                        if execution.session_id == source =>
                    {
                        execution.session_id = destination.id;
                        execution.turn_id = map.turn(execution.turn_id)?;
                    }
                    _ => {}
                }
            }
            ItemBody::Summary {
                progress: ItemSummary::Finished { covered, .. },
            } => *covered = map.cursor(*covered)?,
            ItemBody::Tool { preview, .. } => {
                if let Some(ash_core::ToolResource::Session { session_id }) = &mut preview.resource
                {
                    if *session_id == source {
                        *session_id = destination.id;
                    }
                }
            }
            _ => {}
        }
        turns::insert_item(tx, &item)?;
    }
    for branch_id in map.branches.values() {
        super::super::branch_order::refresh_in(tx, *branch_id)?;
    }
    Ok(map)
}

fn input_prefix(c: &Connection, item_id: ItemId) -> Result<(Item, Input, Option<TurnCursor>)> {
    let item = get_item(c, item_id)?;
    let ItemBody::Message {
        source: MessageSource::User,
        content,
        submission: Some(_),
        ..
    } = &item.body
    else {
        return Err(AppError::Conflict.into());
    };
    let input = Input {
        content: content
            .iter()
            .map(|entry| match entry {
                MessageContent::Text { text } => Content::Text(text.clone()),
                MessageContent::Image {
                    media_type, data, ..
                } => Content::Image {
                    media_type: media_type.clone(),
                    data: data.clone(),
                },
            })
            .collect(),
    };
    let turn = get_turn(c, item.turn_id)?;
    let parent = match &turn.state {
        TurnState::Running { parent, .. } | TurnState::Finished { parent, .. } => *parent,
        _ => return Err(AppError::Conflict.into()),
    };
    let prior: Option<ItemId> = c
        .query_row(
            "SELECT id FROM items WHERE turn_id=?1 AND position<?2 ORDER BY position DESC LIMIT 1",
            params![turn.id.to_string(), integer(item.position)?],
            |row| id(row, "id"),
        )
        .optional()
        .map_err(db)?;
    let prefix = prior
        .map(|item_id| TurnCursor::ThroughItem {
            turn_id: turn.id,
            item_id,
        })
        .or(parent);
    Ok((item, input, prefix))
}

/// Fork before a confirmed user input and return its unchanged draft.
pub fn edit(
    c: &mut Connection,
    item_id: ItemId,
    new_branch: BranchId,
) -> Result<(TurnBranch, Input)> {
    let tx = transaction(c)?;
    let result = edit_in(&tx, item_id, new_branch)?;
    tx.commit().map_err(db)?;
    Ok(result)
}

/// Edit in the caller transaction.
pub fn edit_in(
    tx: &Transaction<'_>,
    item_id: ItemId,
    new_branch: BranchId,
) -> Result<(TurnBranch, Input)> {
    let (item, input, prefix) = input_prefix(tx, item_id)?;
    let request = serde_json::json!({"kind":"edit","item_id":item_id});
    // A fresh edit must target the selected path, not merely any item in the session.
    if matches!(
        branch(tx, new_branch),
        Err(AshError::App(AppError::NotFound))
    ) {
        let selected: BranchId = tx
            .query_row(
                "SELECT selected_branch_id FROM sessions WHERE id=?1",
                [item.session_id.to_string()],
                |row| id(row, "selected_branch_id"),
            )
            .map_err(db)?;
        if !cursor_visible(
            tx,
            &branch(tx, selected)?,
            TurnCursor::ThroughItem {
                turn_id: item.turn_id,
                item_id: item.id,
            },
        )? {
            return Err(AppError::Conflict.into());
        }
    }
    let result = fork_in(tx, item.session_id, new_branch, prefix, request)?;
    Ok((result, input))
}

/// Fork before a confirmed input and atomically submit its original content as a new input.
pub fn regenerate(
    c: &mut Connection,
    item_id: ItemId,
    new_branch: BranchId,
    new_item: ItemId,
    new_turn: TurnId,
    at: &str,
) -> Result<(TurnBranch, Item)> {
    let tx = transaction(c)?;
    let result = regenerate_in(&tx, item_id, new_branch, new_item, new_turn, at)?;
    tx.commit().map_err(db)?;
    Ok(result)
}

/// Regenerate in the caller transaction.
pub fn regenerate_in(
    tx: &Transaction<'_>,
    item_id: ItemId,
    new_branch: BranchId,
    new_item: ItemId,
    new_turn: TurnId,
    at: &str,
) -> Result<(TurnBranch, Item)> {
    let (original, input, prefix) = input_prefix(tx, item_id)?;
    let request = serde_json::json!({"kind":"regenerate","item_id":item_id,"new_item":new_item});
    if matches!(
        branch(tx, new_branch),
        Err(AshError::App(AppError::NotFound))
    ) {
        let selected: BranchId = tx
            .query_row(
                "SELECT selected_branch_id FROM sessions WHERE id=?1",
                [original.session_id.to_string()],
                |row| id(row, "selected_branch_id"),
            )
            .map_err(db)?;
        if !cursor_visible(
            tx,
            &branch(tx, selected)?,
            TurnCursor::ThroughItem {
                turn_id: original.turn_id,
                item_id: original.id,
            },
        )? {
            return Err(AppError::Conflict.into());
        }
    }
    fork_in(tx, original.session_id, new_branch, prefix, request)?;
    let ItemBody::Message { reply_to, .. } = original.body else {
        return Err(AppError::Conflict.into());
    };
    let submitted = submit_in(
        tx,
        &SubmissionRequest {
            branch_id: new_branch,
            item_id: new_item,
            turn_id: new_turn,
            input,
            source: MessageSource::User,
            mode: InputMode::Followup,
            reply_to,
            created_at: at.into(),
        },
    )?;
    Ok((branch(tx, new_branch)?, submitted))
}
