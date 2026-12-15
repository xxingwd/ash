//! Target schema and codecs shared by candidate import and Turn/Item transactions.
//! No connection here opens, upgrades or dual-writes the production data directory.
use crate::{
    bot_migration::TargetBots,
    creation_migration::TargetCreation,
    operation_migration::TargetOperation,
    storage::foundation::{self, Foundation},
    OperationId,
};
use crate::{
    storage::{db, decode, encode, id, integer, natural, query, Result},
    GoalRecord,
};
use ash_core::{
    Content, Item, ItemBody, ItemId, MessageContent, ProviderBoundary, Reference, SessionId,
    ToolProgress, Turn, TurnBranch, TurnCursor, TurnHead, TurnState,
};
use rusqlite::{params, Connection, TransactionBehavior};
use std::{collections::HashMap, sync::Arc};

pub(crate) const SCHEMA: &str = concat!(
    include_str!("storage/base.sql"),
    include_str!("turn_storage.sql"),
    "\n",
    include_str!("turn_branch_storage.sql"),
    include_str!("storage/workspaces.sql"),
    include_str!("creation_storage.sql"),
    include_str!("bot_turn_storage.sql"),
    include_str!("bot_thread_storage.sql"),
    "COMMIT;"
);

pub(crate) struct Candidate<'a> {
    pub turns: &'a [Turn],
    pub items: &'a [Item],
    pub goals: &'a [GoalRecord<Reference>],
    pub branches: &'a [TurnBranch],
    pub operations: &'a [TargetOperation],
    pub foundation: &'a Foundation,
    pub creations: &'a [TargetCreation],
    pub bots: &'a TargetBots,
}

#[cfg(test)]
#[path = "turn_branch_tests.rs"]
mod branch_tests;
#[cfg(test)]
#[path = "turn_image_verification_tests.rs"]
mod image_verification_tests;
#[cfg(test)]
#[path = "turn_storage_tests.rs"]
mod tests;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub turns: Vec<Turn>,
    #[cfg(test)]
    pub items: Vec<Item>,
    pub goals: Vec<GoalRecord<Reference>>,
    pub branches: Vec<TurnBranch>,
    pub operations: Vec<TargetOperation>,
    pub foundation: Foundation,
    pub creations: Vec<TargetCreation>,
    pub bots: TargetBots,
}

pub(crate) struct Verified {
    pub turns: usize,
    pub items: usize,
    pub images: usize,
    pub goals: usize,
    pub branches: usize,
    pub operations: usize,
    pub projects: usize,
    pub sessions: usize,
    pub preferences: usize,
    pub workspaces: usize,
    pub creations: usize,
    pub bot_rows: usize,
    pub domains: Vec<(&'static str, u64)>,
}

pub(crate) fn images(body: &mut ItemBody) -> impl Iterator<Item = (usize, &mut Arc<[u8]>)> {
    let (messages, attachments) = match body {
        ItemBody::Message { content, .. } => (Some(content), None),
        ItemBody::Tool {
            progress: ToolProgress::Finished {
                result: Ok(output), ..
            },
            ..
        } => (None, Some(&mut output.attachments)),
        _ => (None, None),
    };
    messages
        .into_iter()
        .flat_map(|content| {
            content
                .iter_mut()
                .enumerate()
                .filter_map(|(index, content)| match content {
                    MessageContent::Image { data, .. } => Some((index, data)),
                    _ => None,
                })
        })
        .chain(attachments.into_iter().flat_map(|content| {
            content
                .iter_mut()
                .enumerate()
                .filter_map(|(index, content)| match content {
                    Content::Image { data, .. } => Some((index, data)),
                    _ => None,
                })
        }))
}

/// Import one complete candidate atomically. This is not an online append or admission API.
#[cfg(test)]
pub(crate) fn write(
    c: &mut Connection,
    turns: &[Turn],
    items: &[Item],
    goals: &[GoalRecord<Reference>],
) -> Result<()> {
    let branches: std::collections::BTreeMap<_, _> = turns
        .iter()
        .map(|turn| {
            (
                turn.branch_id,
                TurnBranch {
                    id: turn.branch_id,
                    session_id: turn.session_id,
                    fork: None,
                    head: None,
                    request: serde_json::Value::Null,
                    provider_floor: None,
                    next_queue: ash_core::QueueOrder(1),
                },
            )
        })
        .collect();
    let mut branches: Vec<_> = branches.into_values().collect();
    for goal in goals {
        if !branches
            .iter()
            .any(|branch| branch.session_id == goal.session_id)
        {
            branches.push(TurnBranch {
                id: ash_core::BranchId::new(),
                session_id: goal.session_id,
                fork: None,
                head: None,
                request: serde_json::Value::Null,
                provider_floor: None,
                next_queue: ash_core::QueueOrder(1),
            });
        }
    }
    let foundation = foundation::fixture(&branches, []);
    write_candidate(
        c,
        &Candidate {
            turns,
            items,
            goals,
            branches: &branches,
            operations: &[],
            foundation: &foundation,
            creations: &[],
            bots: &TargetBots::default(),
        },
    )
}

pub(crate) fn write_candidate(c: &mut Connection, candidate: &Candidate<'_>) -> Result<()> {
    validate_branches(candidate)?;
    foundation::validate(candidate.foundation, candidate.branches)?;
    let Candidate {
        turns,
        items,
        goals,
        branches,
        operations,
        foundation,
        creations,
        bots,
    } = *candidate;
    // Foreign key enforcement must be enabled before, never inside, the transaction.
    let enabled: bool = c
        .pragma_query_value(None, "foreign_keys", |row| row.get(0))
        .map_err(db)?;
    if !enabled {
        return Err(db("target storage requires foreign_keys=ON"));
    }
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db)?;
    tx.execute_batch("PRAGMA defer_foreign_keys=ON;")
        .map_err(db)?;
    let occupied: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sessions) OR EXISTS(SELECT 1 FROM projects) OR EXISTS(SELECT 1 FROM preferences) OR EXISTS(SELECT 1 FROM turns) OR EXISTS(SELECT 1 FROM items) OR EXISTS(SELECT 1 FROM goals) OR EXISTS(SELECT 1 FROM item_images) OR EXISTS(SELECT 1 FROM branches) OR EXISTS(SELECT 1 FROM host_operations) OR EXISTS(SELECT 1 FROM agent_creations) OR EXISTS(SELECT 1 FROM bots) OR EXISTS(SELECT 1 FROM channels) OR EXISTS(SELECT 1 FROM channel_cursors) OR EXISTS(SELECT 1 FROM bot_workspaces)", [], |row| row.get(0)).map_err(db)?;
    if occupied {
        return Err(db("target import requires an empty candidate database"));
    }
    foundation::write(&tx, foundation)?;
    for turn in turns {
        tx.execute(
            "INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,?4,?5)",
            params![
                turn.id.to_string(),
                turn.session_id.to_string(),
                turn.branch_id.to_string(),
                turn.created_at,
                encode(&turn.state)?
            ],
        )
        .map_err(db)?;
    }
    for item in items {
        insert_item(&tx, item)?;
    }
    for goal in goals {
        tx.execute(
            "INSERT INTO goals(session_id,revision,goal,updated_by) VALUES(?1,?2,?3,?4)",
            params![
                goal.session_id.to_string(),
                integer(goal.revision)?,
                goal.goal.as_ref().map(encode).transpose()?,
                goal.updated_by.as_ref().map(encode).transpose()?
            ],
        )
        .map_err(db)?;
    }
    for branch in branches {
        tx.execute("INSERT INTO branches(id,session_id,fork,head,request,provider_floor,next_queue) VALUES(?1,?2,?3,?4,?5,?6,?7)", params![branch.id.to_string(),branch.session_id.to_string(),branch.fork.as_ref().map(encode).transpose()?,branch.head.as_ref().map(encode).transpose()?,encode(&branch.request)?,branch.provider_floor.as_ref().map(encode).transpose()?,integer(branch.next_queue.0)?]).map_err(db)?;
    }
    for branch in branches {
        crate::storage::branch_order::refresh_in(&tx, branch.id)?;
    }
    for operation in operations {
        tx.execute("INSERT INTO host_operations(owner_session,operation_id,request,receipt) VALUES(?1,?2,?3,?4)", params![operation.owner_session.to_string(),operation.operation_id.0.to_string(),encode(&operation.request)?,encode(&operation.receipt)?]).map_err(db)?;
    }
    for creation in creations {
        tx.execute("INSERT INTO agent_creations(session_id,source_session,source,input_id,request) VALUES(?1,?2,?3,?4,?5)",params![creation.session_id.to_string(),creation.source_session.to_string(),encode(&creation.source)?,creation.input_id.to_string(),encode(&creation.request)?]).map_err(db)?;
    }
    crate::storage::bot_snapshot::write(&tx, bots)?;
    // Deferred, cyclic first-item/owner/parent references are checked at this commit.
    tx.commit().map_err(db)
}

pub(super) fn insert_item(c: &Connection, item: &Item) -> Result<()> {
    let mut body = item.body.clone();
    let data: Vec<_> = images(&mut body)
        .map(|(index, data)| (index, std::mem::take(data)))
        .collect();
    c.execute(
        "INSERT INTO items(id,session_id,turn_id,position,body,provider) VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            item.id.to_string(),
            item.session_id.to_string(),
            item.turn_id.to_string(),
            integer(item.position)?,
            encode(&body)?,
            item.provider.as_ref().map(encode).transpose()?
        ],
    )
    .map_err(db)?;
    for (index, bytes) in data {
        c.execute(
            "INSERT INTO item_images(item_id,content_index,data) VALUES(?1,?2,?3)",
            params![item.id.to_string(), index as i64, bytes.as_ref()],
        )
        .map_err(db)?;
    }
    Ok(())
}

pub(super) fn turn_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Turn> {
    Ok(Turn {
        id: id(row, "id")?,
        session_id: id(row, "session_id")?,
        branch_id: id(row, "branch_id")?,
        created_at: row.get("created_at")?,
        state: decode(row.get("state")?)?,
    })
}

pub(super) fn branch_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TurnBranch> {
    Ok(TurnBranch {
        id: id(row, "id")?,
        session_id: id(row, "session_id")?,
        fork: row
            .get::<_, Option<String>>("fork")?
            .map(decode)
            .transpose()?,
        head: row
            .get::<_, Option<String>>("head")?
            .map(decode)
            .transpose()?,
        request: decode(row.get("request")?)?,
        provider_floor: row
            .get::<_, Option<String>>("provider_floor")?
            .map(decode)
            .transpose()?,
        next_queue: ash_core::QueueOrder(natural(row, "next_queue")?),
    })
}

pub(crate) fn item_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    Ok(Item {
        id: id(row, "id")?,
        session_id: id(row, "session_id")?,
        turn_id: id(row, "turn_id")?,
        position: natural(row, "position")?,
        body: decode(row.get("body")?)?,
        provider: row
            .get::<_, Option<String>>("provider")?
            .map(decode)
            .transpose()?,
    })
}

#[cfg(test)]
pub(crate) fn read(c: &Connection) -> Result<Snapshot> {
    let mut bytes: HashMap<(ItemId, u64), Arc<[u8]>> = query(c, IMAGE_ROWS, [], |row| {
        Ok((
            (id(row, "item_id")?, natural(row, "content_index")?),
            Arc::from(row.get::<_, Vec<u8>>("data")?),
        ))
    })?
    .into_iter()
    .collect();
    let mut items = query(c, ITEM_ROWS, [], item_row)?;
    for item in &mut items {
        for (index, data) in images(&mut item.body) {
            if !data.is_empty() {
                return Err(db("target image bytes must not be duplicated in JSON"));
            }
            *data = bytes
                .remove(&(item.id, index as u64))
                .ok_or_else(|| db("missing target image content"))?;
        }
    }
    if !bytes.is_empty() {
        return Err(db("unexpected target image content"));
    }
    Ok(Snapshot {
        items,
        ..read_facts(c)?
    })
}

fn read_facts(c: &Connection) -> Result<Snapshot> {
    let turns = query(
        c,
        "SELECT id,session_id,branch_id,created_at,state FROM turns ORDER BY id",
        [],
        turn_row,
    )?;
    let goals = query(
        c,
        "SELECT session_id,revision,goal,updated_by FROM goals ORDER BY session_id",
        [],
        |row| {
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
        },
    )?;
    let branches = query(c, "SELECT * FROM branches ORDER BY id", [], branch_row)?;
    let operations = query(
        c,
        "SELECT * FROM host_operations ORDER BY owner_session,operation_id",
        [],
        |row| {
            Ok(TargetOperation {
                owner_session: id(row, "owner_session")?,
                operation_id: OperationId(id(row, "operation_id")?),
                request: decode(row.get("request")?)?,
                receipt: decode(row.get("receipt")?)?,
            })
        },
    )?;
    let creations = query(
        c,
        "SELECT * FROM agent_creations ORDER BY session_id",
        [],
        |row| {
            Ok(TargetCreation {
                session_id: id(row, "session_id")?,
                source_session: id(row, "source_session")?,
                source: decode(row.get("source")?)?,
                input_id: id(row, "input_id")?,
                request: decode(row.get("request")?)?,
            })
        },
    )?;
    Ok(Snapshot {
        turns,
        #[cfg(test)]
        items: Vec::new(),
        goals,
        branches,
        operations,
        foundation: foundation::read(c)?,
        creations,
        bots: crate::storage::bot_snapshot::read_target(c)?,
    })
}

fn validate_branches(candidate: &Candidate<'_>) -> Result<()> {
    let branches: HashMap<_, _> = candidate
        .branches
        .iter()
        .map(|branch| (branch.id, branch))
        .collect();
    if branches.len() != candidate.branches.len()
        || candidate.turns.iter().any(|turn| {
            !branches
                .get(&turn.branch_id)
                .is_some_and(|branch| branch.session_id == turn.session_id)
        })
    {
        return Err(db(
            "target turn branch ownership is missing or belongs to another session",
        ));
    }
    let turns: HashMap<_, _> = candidate.turns.iter().map(|turn| (turn.id, turn)).collect();
    let items: HashMap<_, _> = candidate.items.iter().map(|item| (item.id, item)).collect();
    let execution = |session: SessionId, id| {
        turns.get(&id).is_some_and(|turn| {
            turn.session_id == session
                && matches!(
                    turn.state,
                    TurnState::Running { .. } | TurnState::Finished { .. }
                )
        })
    };
    let through = |session: SessionId, turn_id, item_id| {
        execution(session, turn_id)
            && items
                .get(&item_id)
                .is_some_and(|item| item.session_id == session && item.turn_id == turn_id)
    };
    let cursor = |session: SessionId, cursor: TurnCursor| match cursor {
        TurnCursor::EndOfTurn { turn_id } => turns.get(&turn_id).is_some_and(|turn| {
            turn.session_id == session && matches!(turn.state, TurnState::Finished { .. })
        }),
        TurnCursor::ThroughItem { turn_id, item_id } => through(session, turn_id, item_id),
    };
    for branch in candidate.branches {
        let head_valid = match branch.head {
            None => true,
            Some(TurnHead::Fixed { cursor: value }) => cursor(branch.session_id, value),
            Some(TurnHead::Running { turn_id }) => turns.get(&turn_id).is_some_and(|turn| {
                turn.session_id == branch.session_id
                    && turn.branch_id == branch.id
                    && matches!(turn.state, TurnState::Running { .. })
            }),
        };
        let provider_valid = match branch.provider_floor {
            None => true,
            Some(ProviderBoundary::ThroughTurn { turn_id }) => {
                execution(branch.session_id, turn_id)
            }
            Some(ProviderBoundary::ThroughItem { turn_id, item_id }) => {
                through(branch.session_id, turn_id, item_id)
            }
        };
        if !head_valid
            || !provider_valid
            || branch
                .fork
                .is_some_and(|fork| !cursor(branch.session_id, fork))
        {
            return Err(db("target branch boundary does not identify confirmed history or its running execution"));
        }
    }
    Ok(())
}

/// Import once into the actual destination, then verify the decoded facts before publication.
pub(crate) fn import_verified(c: &mut Connection, candidate: &Candidate<'_>) -> Result<Verified> {
    c.execute_batch("PRAGMA foreign_keys=ON;").map_err(db)?;
    c.execute_batch(SCHEMA).map_err(db)?;
    c.pragma_update(None, "user_version", crate::storage::SCHEMA_VERSION)
        .map_err(db)?;
    write_candidate(c, candidate)?;
    verify_roundtrip(c, candidate)
}

const ITEM_ROWS: &str =
    "SELECT id,session_id,turn_id,position,body,provider FROM items ORDER BY id";
const IMAGE_ROWS: &str =
    "SELECT item_id,content_index,data FROM item_images ORDER BY item_id,content_index";
const ROUNDTRIP_CHANGED: &str = "target fact storage roundtrip changed the candidate";

fn verify_items(c: &Connection, items: &[Item]) -> Result<usize> {
    use rusqlite::types::ValueRef;

    let mut expected: Vec<_> = items.iter().collect();
    expected.sort_unstable_by_key(|item| item.id);
    let mut item_stmt = c.prepare(ITEM_ROWS).map_err(db)?;
    let mut image_stmt = c.prepare(IMAGE_ROWS).map_err(db)?;
    let mut item_rows = item_stmt.query([]).map_err(db)?;
    let mut image_rows = image_stmt.query([]).map_err(db)?;
    let mut image_count = 0;

    // Both scans use their primary-key order. Borrow each SQLite BLOB until the
    // next row, instead of materializing another copy of all candidate images.
    for expected in expected {
        let row = item_rows
            .next()
            .map_err(db)?
            .ok_or_else(|| db(ROUNDTRIP_CHANGED))?;
        let mut actual = item_row(row).map_err(db)?;
        if actual.id != expected.id {
            return Err(db(ROUNDTRIP_CHANGED));
        }
        let mut has_images = false;
        for (_, data) in images(&mut actual.body) {
            has_images = true;
            if !data.is_empty() {
                return Err(db("target image bytes must not be duplicated in JSON"));
            }
        }
        if !has_images {
            if actual != *expected {
                return Err(db(ROUNDTRIP_CHANGED));
            }
            continue;
        }
        let mut expected = expected.clone();
        for (index, data) in images(&mut expected.body) {
            let row = image_rows
                .next()
                .map_err(db)?
                .ok_or_else(|| db("missing target image content"))?;
            if id::<ItemId>(row, "item_id").map_err(db)? != actual.id
                || natural(row, "content_index").map_err(db)? != index as u64
            {
                return Err(db("target image content has an unexpected item or index"));
            }
            let ValueRef::Blob(bytes) = row.get_ref("data").map_err(db)? else {
                return Err(db("target image content is not a BLOB"));
            };
            if bytes != data.as_ref() {
                return Err(db(ROUNDTRIP_CHANGED));
            }
            *data = Arc::default();
            image_count += 1;
        }
        if actual != expected {
            return Err(db(ROUNDTRIP_CHANGED));
        }
    }
    if item_rows.next().map_err(db)?.is_some() {
        return Err(db(ROUNDTRIP_CHANGED));
    }
    if image_rows.next().map_err(db)?.is_some() {
        return Err(db("unexpected target image content"));
    }
    Ok(image_count)
}

fn verify_roundtrip(c: &Connection, candidate: &Candidate<'_>) -> Result<Verified> {
    let Candidate {
        turns,
        items,
        goals,
        branches,
        operations,
        foundation,
        creations,
        bots,
    } = *candidate;
    let images = verify_items(c, items)?;
    let actual = read_facts(c)?;
    let mut expected_turns: Vec<_> = turns.iter().collect();
    expected_turns.sort_unstable_by_key(|turn| turn.id);
    let mut expected_goals: Vec<_> = goals.iter().collect();
    expected_goals.sort_unstable_by_key(|goal| goal.session_id);
    let mut expected_branches: Vec<_> = branches.iter().collect();
    expected_branches.sort_unstable_by_key(|branch| branch.id);
    let mut expected_operations: Vec<_> = operations.iter().collect();
    expected_operations
        .sort_unstable_by_key(|operation| (operation.owner_session, operation.operation_id.0));
    let mut expected_creations: Vec<_> = creations.iter().collect();
    expected_creations.sort_unstable_by_key(|row| row.session_id);
    if !expected_creations.into_iter().eq(actual.creations.iter())
        || actual.foundation != *foundation
        || actual.bots != *bots
        || !expected_branches.into_iter().eq(actual.branches.iter())
        || !expected_operations.into_iter().eq(actual.operations.iter())
        || !expected_turns.into_iter().eq(actual.turns.iter())
        || !expected_goals.into_iter().eq(actual.goals.iter())
    {
        return Err(db(ROUNDTRIP_CHANGED));
    }
    let integrity: String = c
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(db)?;
    let foreign_key_errors = c
        .prepare("PRAGMA foreign_key_check")
        .and_then(|mut statement| statement.exists([]))
        .map_err(db)?;
    if integrity != "ok" || foreign_key_errors {
        return Err(db(
            "target storage failed integrity or foreign key verification",
        ));
    }
    Ok(Verified {
        turns: actual.turns.len(),
        items: items.len(),
        images,
        goals: actual.goals.len(),
        branches: actual.branches.len(),
        operations: actual.operations.len(),
        projects: actual.foundation.projects.len(),
        sessions: actual.foundation.sessions.len(),
        preferences: actual.foundation.preferences.len(),
        workspaces: actual.foundation.workspaces.len(),
        creations: actual.creations.len(),
        domains: crate::storage::inspection::domain_counts(c)?,
        bot_rows: bots.bots.len()
            + bots.workspaces.len()
            + bots.allowed_projects.len()
            + bots.channels.len()
            + bots.inputs.len()
            + bots.tasks.len()
            + bots.deliveries.len()
            + bots.cursors.len(),
    })
}
