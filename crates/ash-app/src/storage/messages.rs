//! Message-tree persistence for the atomic Message/Part cutover.
//! Queue activation and cancellation belong to Runtime; these queries never start work.
use super::{db, decode, encode, id, integer, natural, optional_id, query, Result};
use ash_core::{
    AppError, Branch, BranchId, Delivery, Input, Message, MessageExecution, MessageId, MessageKind,
    MessageRef, MessageResult, Part, PartBody, PartId, QueueOrder, Role, SessionId, Usage,
};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub(super) const SCHEMA: &str = include_str!("messages.sql");

// Only headers are walked. Payloads (especially images) are loaded in a second batch.
const PATH: &str = r#"
WITH RECURSIVE path(id,parent_id,depth) AS (
    SELECT id,parent_id,depth FROM messages WHERE id=?1 AND session_id=?2 AND depth IS NOT NULL
    UNION ALL
    SELECT m.id,m.parent_id,m.depth FROM messages m JOIN path p ON m.id=p.parent_id
    WHERE p.depth>?3
)
SELECT m.* FROM path p JOIN messages m ON m.id=p.id ORDER BY p.depth
"#;
// A summary bounds recursion before any covered payload is loaded. Each probe
// uses message_summaries and the covered message's primary key.
const CONTEXT: &str = r#"
WITH RECURSIVE path(id,parent_id,depth,floor) AS (
    SELECT m.id,m.parent_id,m.depth,(
        SELECT covered.depth FROM message_parts s JOIN messages covered ON covered.id=s.covered_through
        WHERE s.message_id=m.id AND s.kind='summary' ORDER BY s.position DESC LIMIT 1
    ) FROM messages m WHERE m.id=?1 AND m.session_id=?2 AND m.depth IS NOT NULL
    UNION ALL
    SELECT m.id,m.parent_id,m.depth,coalesce(p.floor,(
        SELECT covered.depth FROM message_parts s JOIN messages covered ON covered.id=s.covered_through
        WHERE s.message_id=m.id AND s.kind='summary' ORDER BY s.position DESC LIMIT 1
    )) FROM messages m JOIN path p ON m.id=p.parent_id
    WHERE p.depth>coalesce(p.floor,-1)+1
)
SELECT m.*, m.depth>(SELECT provider_floor FROM branches WHERE id=?3) AS provider_valid FROM path p JOIN messages m ON m.id=p.id ORDER BY p.depth
"#;
const QUEUE: &str =
    "SELECT * FROM messages WHERE branch_id=?1 AND delivery_kind='queued' ORDER BY queue_order";
const PARTS: &str = "SELECT p.* FROM json_each(?1) ids JOIN message_parts p ON p.message_id=ids.value ORDER BY p.message_id,p.position";
const IMAGES: &str = "SELECT i.* FROM json_each(?1) ids JOIN message_parts p ON p.message_id=ids.value JOIN part_images i ON i.part_id=p.id ORDER BY i.part_id,i.position";

fn branch_row(row: &Row<'_>) -> rusqlite::Result<Branch> {
    Ok(Branch {
        id: id(row, "id")?,
        session_id: id(row, "session_id")?,
        fork_message_id: optional_id(row, "fork_message_id")?,
        head_message_id: optional_id(row, "head_message_id")?,
    })
}
fn message_row(row: &Row<'_>) -> rusqlite::Result<Message> {
    let session_id = id(row, "session_id")?;
    let queue = match row.get::<_, Option<String>>("delivery_kind")?.as_deref() {
        Some("queued") => Some(Delivery::Queued),
        Some("claimed") => Some(Delivery::Claimed {
            by: id(row, "delivery_by")?,
        }),
        Some("consumed") => Some(Delivery::Consumed {
            by: MessageRef {
                session_id,
                message_id: id(row, "delivery_by")?,
                part_id: optional_id(row, "delivery_part")?,
            },
        }),
        Some("withdrawn") => Some(Delivery::Withdrawn {
            at: row.get("delivery_at")?,
        }),
        _ => None,
    };
    let usage = Usage {
        input_tokens: natural(row, "input_tokens")?,
        output_tokens: natural(row, "output_tokens")?,
        generation_ms: natural(row, "generation_ms")?,
    };
    let execution = match row.get::<_, Option<String>>("execution_kind")?.as_deref() {
        Some("running") => Some(MessageExecution::Running {
            started_at: row.get("started_at")?,
            usage,
        }),
        Some("finished") => Some(MessageExecution::Finished {
            started_at: row.get("started_at")?,
            finished_at: row.get("finished_at")?,
            result: decode(row.get("result")?)?,
            usage,
        }),
        _ => None,
    };
    Ok(Message {
        id: id(row, "id")?,
        session_id,
        branch_id: id(row, "branch_id")?,
        parent_id: optional_id(row, "parent_id")?,
        role: match row.get::<_, String>("role")?.as_str() {
            "user" => Role::User,
            "assistant" => Role::Assistant,
            "system" => Role::System,
            _ => return Err(rusqlite::Error::InvalidQuery),
        },
        kind: match row.get::<_, String>("kind")?.as_str() {
            "normal" => MessageKind::Normal,
            "compaction" => MessageKind::Compaction,
            _ => return Err(rusqlite::Error::InvalidQuery),
        },
        parts: Vec::new(),
        queue_order: row
            .get::<_, Option<i64>>("queue_order")?
            .map(|v| QueueOrder(v as u64)),
        queue,
        execution,
        reply_to: row
            .get::<_, Option<String>>("reply_to")?
            .map(decode)
            .transpose()?,
        source: row
            .get::<_, Option<String>>("source")?
            .map(decode)
            .transpose()?,
        created_at: row.get("created_at")?,
    })
}
fn part_row(row: &Row<'_>) -> rusqlite::Result<(MessageId, Part)> {
    let body: PartBody = decode(row.get("payload")?)?;
    Ok((
        id(row, "message_id")?,
        Part {
            id: id(row, "id")?,
            body,
            provider: row
                .get::<_, Option<String>>("provider")?
                .map(decode)
                .transpose()?,
        },
    ))
}
fn load_parts(c: &Connection, mut messages: Vec<Message>) -> Result<Vec<Message>> {
    if messages.is_empty() {
        return Ok(messages);
    }
    let positions: HashMap<_, _> = messages
        .iter()
        .enumerate()
        .map(|(i, m)| (m.id, i))
        .collect();
    let ids = encode(&messages.iter().map(|m| m.id).collect::<Vec<_>>())?;
    let mut images: HashMap<PartId, Vec<std::sync::Arc<[u8]>>> = HashMap::new();
    for (id, data) in query(c, IMAGES, [&ids], |row| {
        Ok((
            id::<PartId>(row, "part_id")?,
            row.get::<_, Vec<u8>>("data")?,
        ))
    })? {
        images.entry(id).or_default().push(data.into());
    }
    for (id, mut part) in query(c, PARTS, [&ids], part_row)? {
        super::images::restore(&mut part.body, images.remove(&part.id).unwrap_or_default())?;
        messages[positions[&id]].parts.push(part);
    }
    Ok(messages)
}
pub(super) fn branch(c: &Connection, id: BranchId) -> Result<Branch> {
    c.query_row(
        "SELECT * FROM branches WHERE id=?1",
        [id.to_string()],
        branch_row,
    )
    .optional()
    .map_err(db)?
    .ok_or_else(|| AppError::NotFound.into())
}
fn message_header(c: &Connection, id: MessageId) -> Result<Message> {
    c.query_row(
        "SELECT * FROM messages WHERE id=?1",
        [id.to_string()],
        message_row,
    )
    .optional()
    .map_err(db)?
    .ok_or_else(|| AppError::NotFound.into())
}
pub(super) fn message(c: &Connection, id: MessageId) -> Result<Message> {
    load_parts(c, vec![message_header(c, id)?])?
        .pop()
        .ok_or_else(|| AppError::NotFound.into())
}
fn selected(c: &Connection, session: SessionId) -> Result<(BranchId, u64)> {
    c.query_row(
        "SELECT selected_branch_id,revision FROM sessions WHERE id=?1",
        [session.to_string()],
        |r| Ok((id(r, "selected_branch_id")?, natural(r, "revision")?)),
    )
    .optional()
    .map_err(db)?
    .ok_or_else(|| AppError::NotFound.into())
}
fn ensure_idle(c: &Connection, session: SessionId) -> Result<()> {
    let active: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE session_id=?1 AND execution_kind='running')", [session.to_string()], |r|r.get(0)).map_err(db)?;
    if active {
        return Err(AppError::Busy.into());
    }
    Ok(())
}
fn revise(c: &Connection, session: SessionId) -> Result<()> {
    c.execute(
        "UPDATE sessions SET revision=revision+1 WHERE id=?1",
        [session.to_string()],
    )
    .map_err(db)?;
    Ok(())
}
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum BranchRequest {
    Root,
    Fork {
        after: Option<MessageId>,
    },
    Regenerate {
        assistant: MessageId,
        input: MessageId,
    },
    Edit {
        user: MessageId,
    },
}
fn replay_branch(
    c: &Connection,
    session: SessionId,
    new_id: BranchId,
    request: &BranchRequest,
) -> Result<Option<Branch>> {
    let existing = c
        .query_row(
            "SELECT * FROM branches WHERE id=?1",
            [new_id.to_string()],
            |r| Ok((branch_row(r)?, decode::<BranchRequest>(r.get("request")?)?)),
        )
        .optional()
        .map_err(db)?;
    existing
        .map(|(branch, stored)| {
            if branch.session_id != session || stored != *request {
                return Err(AppError::Conflict.into());
            }
            Ok(branch)
        })
        .transpose()
}
fn insert_branch(c: &Connection, value: &Branch, request: &BranchRequest) -> Result<()> {
    c.execute(
        "INSERT INTO branches(id,session_id,fork_message_id,head_message_id,request) VALUES(?1,?2,?3,?4,?5)",
        params![
            value.id.to_string(),
            value.session_id.to_string(),
            value.fork_message_id.map(|v| v.to_string()),
            value.head_message_id.map(|v| v.to_string()),
            encode(request)?
        ],
    )
    .map_err(db)?;
    Ok(())
}
pub(super) fn create_root(c: &Connection, value: &Branch) -> Result<()> {
    if value.fork_message_id.is_some() || value.head_message_id.is_some() {
        return Err(AppError::Conflict.into());
    }
    insert_branch(c, value, &BranchRequest::Root)
}
fn is_ancestor(
    c: &Connection,
    session: SessionId,
    head: Option<MessageId>,
    target: MessageId,
) -> Result<bool> {
    let Some(head) = head else { return Ok(false) };
    let depth: Option<i64> = c
        .query_row(
            "SELECT depth FROM messages WHERE id=?1 AND session_id=?2 AND depth IS NOT NULL",
            params![target.to_string(), session.to_string()],
            |r| r.get(0),
        )
        .optional()
        .map_err(db)?;
    let Some(depth) = depth else { return Ok(false) };
    // A depth match is only a bound. The ID on that exact parent path must match.
    c.query_row("WITH RECURSIVE path(id,parent_id,depth) AS (
        SELECT id,parent_id,depth FROM messages WHERE id=?1 AND session_id=?2 AND depth>=?3
        UNION ALL SELECT m.id,m.parent_id,m.depth FROM messages m JOIN path p ON m.id=p.parent_id WHERE p.depth>?3
    ) SELECT EXISTS(SELECT 1 FROM path WHERE id=?4)", params![head.to_string(),session.to_string(),depth,target.to_string()], |r|r.get(0)).map_err(db)
}

/// Runtime must first cancel and join the old execution; the transaction rejects races.
/// Repeating a completed request never resets its cursor or selects it again.
pub(super) fn fork(
    c: &mut Connection,
    session: SessionId,
    new_id: BranchId,
    after: Option<MessageId>,
    revision: u64,
) -> Result<Branch> {
    let tx = c.transaction().map_err(db)?;
    let value = fork_in(
        &tx,
        session,
        new_id,
        after,
        revision,
        &BranchRequest::Fork { after },
    )?;
    tx.commit().map_err(db)?;
    Ok(value)
}
fn fork_in(
    c: &Connection,
    session: SessionId,
    new_id: BranchId,
    after: Option<MessageId>,
    revision: u64,
    request: &BranchRequest,
) -> Result<Branch> {
    if let Some(existing) = replay_branch(c, session, new_id, request)? {
        return Ok(existing);
    }
    let (current, actual_revision) = selected(c, session)?;
    if revision != actual_revision {
        return Err(AppError::Conflict.into());
    }
    ensure_idle(c, session)?;
    let source = branch(c, current)?;
    if let Some(target) = after {
        if !is_ancestor(c, session, source.head_message_id, target)? {
            return Err(AppError::Conflict.into());
        }
    }
    let value = Branch {
        id: new_id,
        session_id: session,
        fork_message_id: after,
        head_message_id: after,
    };
    insert_branch(c, &value, request)?;
    c.execute(
        "UPDATE sessions SET selected_branch_id=?1,revision=revision+1 WHERE id=?2",
        params![new_id.to_string(), session.to_string()],
    )
    .map_err(db)?;
    Ok(value)
}
/// Fork before the original input, then enqueue a new input in the same transaction.
/// The original assistant identity is part of the immutable request fingerprint.
pub(super) fn regenerate(
    c: &mut Connection,
    assistant: MessageId,
    new_branch: BranchId,
    new_input: MessageId,
    revision: u64,
    at: String,
) -> Result<(Branch, Enqueued)> {
    let tx = c.transaction().map_err(db)?;
    let output = message_header(&tx, assistant)?;
    if output.role != Role::Assistant || output.kind != MessageKind::Normal {
        return Err(AppError::Conflict.into());
    }
    let trigger = output.reply_to.as_ref().ok_or(AppError::Conflict)?;
    let user = message(&tx, trigger.message_id)?;
    if user.session_id != output.session_id
        || user.queue != Some(Delivery::Claimed { by: assistant })
    {
        return Err(AppError::Conflict.into());
    }
    let request = BranchRequest::Regenerate {
        assistant,
        input: new_input,
    };
    if replay_branch(&tx, output.session_id, new_branch, &request)?.is_none() {
        let (selected, _) = selected(&tx, output.session_id)?;
        let source = branch(&tx, selected)?;
        if !is_ancestor(&tx, output.session_id, source.head_message_id, assistant)? {
            return Err(AppError::Conflict.into());
        }
    }
    let value = fork_in(
        &tx,
        output.session_id,
        new_branch,
        user.parent_id,
        revision,
        &request,
    )?;
    let submitted = enqueue_in(
        &tx,
        Submission {
            id: new_input,
            branch_id: new_branch,
            input: user.input_content(),
            reply_to: user.reply_to,
            source: None,
            created_at: at,
        },
    )?;
    tx.commit().map_err(db)?;
    Ok((value, submitted))
}
/// Editing sent input preserves history and returns a draft without enqueueing it.
pub(super) fn edit(
    c: &mut Connection,
    user_id: MessageId,
    new_branch: BranchId,
    revision: u64,
) -> Result<(Branch, Input)> {
    let tx = c.transaction().map_err(db)?;
    let user = message(&tx, user_id)?;
    if user.role != Role::User
        || user.source.is_some()
        || !matches!(user.queue, Some(Delivery::Claimed { .. }))
    {
        return Err(AppError::Conflict.into());
    }
    let request = BranchRequest::Edit { user: user_id };
    if replay_branch(&tx, user.session_id, new_branch, &request)?.is_none() {
        let (selected, _) = selected(&tx, user.session_id)?;
        let source = branch(&tx, selected)?;
        if !is_ancestor(&tx, user.session_id, source.head_message_id, user_id)? {
            return Err(AppError::Conflict.into());
        }
    }
    let value = fork_in(
        &tx,
        user.session_id,
        new_branch,
        user.parent_id,
        revision,
        &request,
    )?;
    tx.commit().map_err(db)?;
    Ok((value, user.input_content()))
}
pub(super) fn select(
    c: &mut Connection,
    session: SessionId,
    target: BranchId,
    revision: u64,
) -> Result<Branch> {
    let tx = c.transaction().map_err(db)?;
    let value = branch(&tx, target)?;
    if value.session_id != session {
        return Err(AppError::Conflict.into());
    }
    let (current, actual) = selected(&tx, session)?;
    if current == target {
        return Ok(value);
    }
    if revision != actual {
        return Err(AppError::Conflict.into());
    }
    ensure_idle(&tx, session)?;
    tx.execute(
        "UPDATE sessions SET selected_branch_id=?1,revision=revision+1 WHERE id=?2",
        params![target.to_string(), session.to_string()],
    )
    .map_err(db)?;
    tx.commit().map_err(db)?;
    Ok(value)
}
pub(super) fn history(c: &Connection, branch_id: BranchId) -> Result<Vec<Message>> {
    let value = branch(c, branch_id)?;
    path(c, value.session_id, value.head_message_id, 0)
}
/// The model sees the selected parent path after the latest summary coverage.
/// Inherited provider signatures are invalidated in this projection, never in storage.
pub(super) fn context(c: &Connection, branch_id: BranchId) -> Result<Vec<Message>> {
    let branch = branch(c, branch_id)?;
    let Some(head) = branch.head_message_id else {
        return Ok(Vec::new());
    };
    let headers = query(
        c,
        CONTEXT,
        params![
            head.to_string(),
            branch.session_id.to_string(),
            branch_id.to_string()
        ],
        |r| Ok((message_row(r)?, r.get::<_, bool>("provider_valid")?)),
    )?;
    let validity = headers.iter().map(|(_, valid)| *valid).collect::<Vec<_>>();
    let mut messages = load_parts(c, headers.into_iter().map(|(m, _)| m).collect())?;
    let mut before_summary = false;
    for (message, valid) in messages.iter_mut().zip(validity).rev() {
        for part in message.parts.iter_mut().rev() {
            before_summary |= matches!(part.body, PartBody::Summary { .. });
            if before_summary || !valid || message.branch_id != branch_id {
                part.provider = None;
            }
        }
    }
    Ok(messages)
}
fn path(
    c: &Connection,
    session: SessionId,
    head: Option<MessageId>,
    floor: i64,
) -> Result<Vec<Message>> {
    let Some(head) = head else {
        return Ok(Vec::new());
    };
    load_parts(
        c,
        query(
            c,
            PATH,
            params![head.to_string(), session.to_string(), floor],
            message_row,
        )?,
    )
}
/// Includes the anchor and its predecessors, never scans descendants or siblings.
#[cfg(test)]
pub(super) fn history_window(
    c: &Connection,
    branch_id: BranchId,
    anchor: MessageId,
    limit: u32,
) -> Result<Vec<Message>> {
    let value = branch(c, branch_id)?;
    if !is_ancestor(c, value.session_id, value.head_message_id, anchor)? {
        return Err(AppError::NotFound.into());
    }
    if limit == 0 {
        return Ok(Vec::new());
    }
    let depth: i64 = c
        .query_row(
            "SELECT depth FROM messages WHERE id=?1",
            [anchor.to_string()],
            |r| r.get(0),
        )
        .map_err(db)?;
    path(
        c,
        value.session_id,
        Some(anchor),
        (depth - i64::from(limit) + 1).max(0),
    )
}
pub(super) fn pending(c: &Connection, branch_id: BranchId) -> Result<Vec<Message>> {
    load_parts(c, query(c, QUEUE, [branch_id.to_string()], message_row)?)
}

pub(super) struct Submission {
    pub id: MessageId,
    pub branch_id: BranchId,
    pub input: Input,
    pub reply_to: Option<MessageRef>,
    pub source: Option<MessageRef>,
    pub created_at: String,
}
pub(super) struct Enqueued {
    pub message: Message,
    pub inserted: bool,
}
pub(super) fn enqueue(c: &mut Connection, submission: Submission) -> Result<Enqueued> {
    let tx = c.transaction().map_err(db)?;
    let value = enqueue_in(&tx, submission)?;
    tx.commit().map_err(db)?;
    Ok(value)
}
fn enqueue_in(c: &Connection, submission: Submission) -> Result<Enqueued> {
    let value = branch(c, submission.branch_id)?;
    if let Some(existing) = c
        .query_row(
            "SELECT * FROM messages WHERE id=?1",
            [submission.id.to_string()],
            message_row,
        )
        .optional()
        .map_err(db)?
    {
        let existing = load_parts(c, vec![existing])?
            .pop()
            .ok_or(AppError::NotFound)?;
        return if existing.branch_id == submission.branch_id
            && existing.role == Role::User
            && existing.input_content() == submission.input
            && existing.reply_to == submission.reply_to
            && existing.source == submission.source
        {
            Ok(Enqueued {
                message: existing,
                inserted: false,
            })
        } else {
            Err(AppError::Conflict.into())
        };
    }
    if selected(c, value.session_id)?.0 != value.id {
        return Err(AppError::Conflict.into());
    }
    let order = c
        .query_row(
            "UPDATE branches SET next_queue=next_queue+1 WHERE id=?1 RETURNING next_queue-1",
            [value.id.to_string()],
            |r| natural(r, "next_queue-1"),
        )
        .map_err(db)?;
    let mut input = Message::input(
        submission.id,
        value.session_id,
        value.id,
        submission.input,
        QueueOrder(order),
        submission.created_at,
    );
    input.reply_to = submission.reply_to;
    input.source = submission.source;
    input.validate()?;
    insert_message(c, &input, None)?;
    revise(c, value.session_id)?;
    Ok(Enqueued {
        message: input,
        inserted: true,
    })
}
fn insert_message(c: &Connection, m: &Message, depth: Option<i64>) -> Result<()> {
    let (delivery, by, part, at) = match &m.queue {
        Some(Delivery::Queued) => (Some("queued"), None, None, None),
        Some(Delivery::Claimed { by }) => (Some("claimed"), Some(*by), None, None),
        Some(Delivery::Consumed { by }) => {
            (Some("consumed"), Some(by.message_id), by.part_id, None)
        }
        Some(Delivery::Withdrawn { at }) => (Some("withdrawn"), None, None, Some(at)),
        None => (None, None, None, None),
    };
    let (execution, started) = match &m.execution {
        Some(MessageExecution::Running { started_at, .. }) => (Some("running"), Some(started_at)),
        _ => (None, None),
    };
    c.execute("INSERT INTO messages(id,session_id,branch_id,parent_id,depth,role,kind,reply_to,source,queue_order,delivery_kind,delivery_by,delivery_part,delivery_at,execution_kind,started_at,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",params![
        m.id.to_string(),m.session_id.to_string(),m.branch_id.to_string(),m.parent_id.map(|v|v.to_string()),depth,
        match m.role {Role::User=>"user",Role::Assistant=>"assistant",Role::System=>"system"},
        match m.kind {MessageKind::Normal=>"normal",MessageKind::Compaction=>"compaction"},
        m.reply_to.as_ref().map(encode).transpose()?,m.source.as_ref().map(encode).transpose()?,m.queue_order.map(|v|integer(v.0)).transpose()?,
        delivery,by.map(|v|v.to_string()),part.map(|v|v.to_string()),at,execution,started,m.created_at
    ]).map_err(db)?;
    insert_parts(c, m.id, 0, &m.parts)
}
fn insert_parts(c: &Connection, message: MessageId, start: usize, parts: &[Part]) -> Result<()> {
    let mut statement=c.prepare_cached("INSERT INTO message_parts(id,message_id,position,kind,payload,provider,covered_through) VALUES(?1,?2,?3,?4,?5,?6,?7)").map_err(db)?;
    let mut image_statement = c
        .prepare_cached("INSERT INTO part_images(part_id,position,data) VALUES(?1,?2,?3)")
        .map_err(db)?;
    for (i, part) in parts.iter().enumerate() {
        let (body, images) = super::images::split(&part.body);
        let (kind, coverage) = match &body {
            PartBody::Text { .. } => ("text", None),
            PartBody::Reasoning { .. } => ("reasoning", None),
            PartBody::Tool { .. } => ("tool", None),
            PartBody::Image { .. } => ("image", None),
            PartBody::Summary {
                covered_through, ..
            } => ("summary", Some(*covered_through)),
        };
        statement
            .execute(params![
                part.id.to_string(),
                message.to_string(),
                integer((start + i) as u64)?,
                kind,
                encode(&body)?,
                part.provider.as_ref().map(encode).transpose()?,
                coverage.map(|v| v.to_string())
            ])
            .map_err(db)?;
        for (position, data) in images.iter().enumerate() {
            image_statement
                .execute(params![
                    part.id.to_string(),
                    integer(position as u64)?,
                    data.as_ref()
                ])
                .map_err(db)?;
        }
    }
    Ok(())
}
/// The reservation set is owned by Runtime; a reserved head blocks all later inputs.
pub(super) fn claim_head(
    c: &mut Connection,
    branch_id: BranchId,
    assistant_id: MessageId,
    reserved: &HashSet<MessageId>,
    started: String,
) -> Result<Option<(Message, Message)>> {
    let tx = c.transaction().map_err(db)?;
    let mut value = branch(&tx, branch_id)?;
    if selected(&tx, value.session_id)?.0 != branch_id {
        return Err(AppError::Conflict.into());
    }
    ensure_idle(&tx, value.session_id)?;
    let head = tx
        .query_row(
            &format!("{QUEUE} LIMIT 1"),
            [branch_id.to_string()],
            message_row,
        )
        .optional()
        .map_err(db)?;
    let Some(head) = head else { return Ok(None) };
    if reserved.contains(&head.id) {
        return Ok(None);
    }
    let mut input = load_parts(&tx, vec![head])?
        .pop()
        .ok_or(AppError::NotFound)?;
    let depth = match value.head_message_id {
        None => 0,
        Some(id) => tx
            .query_row(
                "SELECT depth+1 FROM messages WHERE id=?1",
                [id.to_string()],
                |r| r.get::<_, i64>(0),
            )
            .map_err(db)?,
    };
    let assistant = value.claim(&mut input, assistant_id, started)?;
    // The delivery reference is deferred until its assistant is inserted below.
    tx.execute("UPDATE messages SET parent_id=?1,depth=?2,delivery_kind='claimed',delivery_by=?3 WHERE id=?4",params![input.parent_id.map(|v|v.to_string()),depth,assistant.id.to_string(),input.id.to_string()]).map_err(db)?;
    insert_message(&tx, &assistant, Some(depth + 1))?;
    tx.execute(
        "UPDATE branches SET head_message_id=?1 WHERE id=?2",
        params![assistant.id.to_string(), branch_id.to_string()],
    )
    .map_err(db)?;
    revise(&tx, value.session_id)?;
    tx.commit().map_err(db)?;
    Ok(Some((input, assistant)))
}
pub(super) fn withdraw(c: &mut Connection, id: MessageId, at: String) -> Result<Message> {
    let tx = c.transaction().map_err(db)?;
    let mut input = message(&tx, id)?;
    input.withdraw(at)?;
    let Some(Delivery::Withdrawn { at }) = &input.queue else {
        return Err(AppError::Conflict.into());
    };
    tx.execute(
        "UPDATE messages SET delivery_kind='withdrawn',delivery_at=?1 WHERE id=?2",
        params![at, id.to_string()],
    )
    .map_err(db)?;
    revise(&tx, input.session_id)?;
    tx.commit().map_err(db)?;
    Ok(input)
}
pub(super) struct Consumption {
    pub input: MessageId,
    pub part: PartId,
}
/// Confirmed output, consumed Agent inputs and usage are one durability boundary.
pub(super) fn confirm(
    c: &mut Connection,
    id: MessageId,
    parts: Vec<Part>,
    usage: Usage,
    consumed: &[Consumption],
) -> Result<Message> {
    let tx = c.transaction().map_err(db)?;
    let mut value = message(&tx, id)?;
    for part in &parts {
        if let PartBody::Summary {
            covered_through, ..
        } = part.body
        {
            if !is_ancestor(&tx, value.session_id, value.parent_id, covered_through)? {
                return Err(AppError::Conflict.into());
            }
        }
    }
    let start = value.parts.len();
    value.confirm(parts, usage)?;
    insert_parts(&tx, id, start, &value.parts[start..])?;
    let received = parts_received(&value.parts[start..]);
    if received.len() != consumed.len() {
        return Err(AppError::Conflict.into());
    }
    for item in consumed {
        if !value.parts[start..]
            .iter()
            .any(|p| p.id == item.part && matches!(p.body, PartBody::Tool { .. }))
        {
            return Err(AppError::Conflict.into());
        }
        let mut input = message(&tx, item.input)?;
        if input.branch_id != value.branch_id {
            return Err(AppError::Conflict.into());
        }
        let received = received
            .iter()
            .find(|(part, m)| *part == item.part && m.message_id == item.input)
            .ok_or(AppError::Conflict)?
            .1;
        if input.input_content() != received.input
            || input
                .source
                .as_ref()
                .is_none_or(|source| source.session_id != received.session_id)
        {
            return Err(AppError::Conflict.into());
        }
        input.consume(value.reference(Some(item.part)))?;
        tx.execute("UPDATE messages SET delivery_kind='consumed',delivery_by=?1,delivery_part=?2 WHERE id=?3",params![id.to_string(),item.part.to_string(),input.id.to_string()]).map_err(db)?;
    }
    tx.execute(
        "UPDATE messages SET input_tokens=?1,output_tokens=?2,generation_ms=?3 WHERE id=?4",
        params![
            integer(usage.input_tokens)?,
            integer(usage.output_tokens)?,
            integer(usage.generation_ms)?,
            id.to_string()
        ],
    )
    .map_err(db)?;
    revise(&tx, value.session_id)?;
    tx.commit().map_err(db)?;
    Ok(value)
}
fn parts_received(parts: &[Part]) -> Vec<(PartId, &ash_core::ReceivedInput)> {
    parts
        .iter()
        .flat_map(|part| match &part.body {
            PartBody::Tool {
                progress:
                    ash_core::ToolProgress::Finished {
                        result: Ok(output), ..
                    },
                ..
            } => output
                .messages
                .iter()
                .map(|m| (part.id, m))
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        })
        .collect()
}
pub(super) fn finish(
    c: &mut Connection,
    id: MessageId,
    result: MessageResult,
    at: String,
    usage: Usage,
) -> Result<Message> {
    let tx = c.transaction().map_err(db)?;
    let mut value = message(&tx, id)?;
    value.finish(result.clone(), at.clone(), usage)?;
    tx.execute("UPDATE messages SET execution_kind='finished',finished_at=?1,result=?2,input_tokens=?3,output_tokens=?4,generation_ms=?5 WHERE id=?6",params![at,encode(&result)?,integer(usage.input_tokens)?,integer(usage.output_tokens)?,integer(usage.generation_ms)?,id.to_string()]).map_err(db)?;
    revise(&tx, value.session_id)?;
    tx.commit().map_err(db)?;
    Ok(value)
}
pub(super) fn recover(c: &mut Connection, at: &str) -> Result<usize> {
    let tx = c.transaction().map_err(db)?;
    tx.execute("UPDATE sessions SET revision=revision+1 WHERE id IN(SELECT session_id FROM messages WHERE execution_kind='running')",[]).map_err(db)?;
    let count=tx.execute("UPDATE messages SET execution_kind='finished',finished_at=max(started_at,?1),result=?2 WHERE execution_kind='running'",params![at,encode(&MessageResult::Interrupted)?]).map_err(db)?;
    tx.commit().map_err(db)?;
    Ok(count)
}

#[cfg(test)]
mod tests;

pub(super) fn branches(c: &Connection, session: SessionId) -> Result<Vec<Branch>> {
    query(
        c,
        "SELECT * FROM branches WHERE session_id=?1 ORDER BY rowid",
        [session.to_string()],
        branch_row,
    )
}
pub(super) fn communications(
    c: &Connection,
    root: SessionId,
) -> Result<Vec<std::sync::Arc<Message>>> {
    Ok(load_parts(c,query(c,"SELECT m.* FROM messages m JOIN sessions s ON s.id=m.session_id WHERE s.root_id=?1 AND m.source IS NOT NULL ORDER BY m.rowid",[root.to_string()],message_row)?)?.into_iter().map(std::sync::Arc::new).collect())
}
pub(super) fn compact(c: &mut Connection, branch_id: BranchId) -> Result<Message> {
    let tx = c.transaction().map_err(db)?;
    let branch = branch(&tx, branch_id)?;
    if selected(&tx, branch.session_id)?.0 != branch_id {
        return Err(AppError::Conflict.into());
    }
    ensure_idle(&tx, branch.session_id)?;
    let depth = branch
        .head_message_id
        .map(|id| {
            tx.query_row(
                "SELECT depth+1 FROM messages WHERE id=?1",
                [id.to_string()],
                |r| r.get::<_, i64>(0),
            )
            .map_err(db)
        })
        .transpose()?
        .unwrap_or(0);
    let at = super::now();
    let value = Message {
        id: MessageId::new(),
        session_id: branch.session_id,
        branch_id,
        parent_id: branch.head_message_id,
        role: Role::System,
        kind: MessageKind::Compaction,
        parts: Vec::new(),
        queue_order: None,
        queue: None,
        execution: Some(MessageExecution::Running {
            started_at: at.clone(),
            usage: Usage::default(),
        }),
        reply_to: None,
        source: None,
        created_at: at,
    };
    insert_message(&tx, &value, Some(depth))?;
    tx.execute(
        "UPDATE branches SET head_message_id=?1 WHERE id=?2",
        params![value.id.to_string(), branch_id.to_string()],
    )
    .map_err(db)?;
    revise(&tx, branch.session_id)?;
    tx.commit().map_err(db)?;
    Ok(value)
}

pub(super) fn copy(c: &mut Connection, source: SessionId, destination: SessionId) -> Result<()> {
    let tx = c.transaction().map_err(db)?;
    let origin = crate::Origin { session_id: source };
    match super::get_session(&tx, destination) {
        Ok(existing) => {
            return if existing.origin.as_ref() == Some(&origin) {
                Ok(())
            } else {
                Err(AppError::Conflict.into())
            }
        }
        Err(ash_core::AshError::App(AppError::NotFound)) => {}
        Err(error) => return Err(error),
    }
    ensure_idle(&tx, source)?;
    let session = super::get_session(&tx, source)?;
    let headers = query(
        &tx,
        "SELECT * FROM messages WHERE session_id=?1 ORDER BY depth,id",
        [source.to_string()],
        message_row,
    )?;
    let depths = query(
        &tx,
        "SELECT depth FROM messages WHERE session_id=?1 ORDER BY depth,id",
        [source.to_string()],
        |r| r.get::<_, Option<i64>>(0),
    )?;
    let (branches, messages, ids) = crate::copy::history(
        source,
        destination,
        branches(&tx, source)?,
        load_parts(&tx, headers)?,
    );
    tx.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,title,config,origin,created_at) VALUES(?1,?2,?1,?3,?4,?5,?6,?7,?8)",params![destination.to_string(),session.project_id.to_string(),ids[&session.selected_branch_id].to_string(),session.name,session.title,encode(&session.config)?,encode(&origin)?,super::now()]).map_err(db)?;
    for b in &branches {
        create_root(&tx, &Branch::root(b.id, destination))?;
    }
    // User content is inserted while pending, then attached in parent order.
    for m in messages.iter().filter(|m| m.role == Role::User) {
        let mut pending = m.clone();
        pending.parent_id = None;
        pending.queue = Some(Delivery::Queued);
        insert_message(&tx, &pending, None)?;
    }
    for (m, depth) in messages.iter().zip(depths) {
        if m.role == Role::User {
            match &m.queue {
                Some(Delivery::Claimed { by }) => {
                    tx.execute("UPDATE messages SET parent_id=?1,depth=?2,delivery_kind='claimed',delivery_by=?3 WHERE id=?4",params![m.parent_id.map(|id|id.to_string()),depth,by.to_string(),m.id.to_string()]).map_err(db)?;
                }
                Some(Delivery::Consumed { by }) => {
                    tx.execute("UPDATE messages SET delivery_kind='consumed',delivery_by=?1,delivery_part=?2 WHERE id=?3",params![by.message_id.to_string(),by.part_id.map(|id|id.to_string()),m.id.to_string()]).map_err(db)?;
                }
                Some(Delivery::Withdrawn { at }) => {
                    tx.execute(
                        "UPDATE messages SET delivery_kind='withdrawn',delivery_at=?1 WHERE id=?2",
                        params![at, m.id.to_string()],
                    )
                    .map_err(db)?;
                }
                _ => {}
            }
        } else {
            let Some(MessageExecution::Finished {
                started_at,
                finished_at,
                result,
                usage,
            }) = &m.execution
            else {
                return Err(AppError::Busy.into());
            };
            let mut running = m.clone();
            running.execution = Some(MessageExecution::Running {
                started_at: started_at.clone(),
                usage: Usage::default(),
            });
            insert_message(&tx, &running, depth)?;
            tx.execute("UPDATE messages SET execution_kind='finished',finished_at=?1,result=?2,input_tokens=?3,output_tokens=?4,generation_ms=?5 WHERE id=?6",params![finished_at,encode(result)?,integer(usage.input_tokens)?,integer(usage.output_tokens)?,integer(usage.generation_ms)?,m.id.to_string()]).map_err(db)?;
        }
    }
    for b in &branches {
        tx.execute("UPDATE branches SET fork_message_id=?1,head_message_id=?2,next_queue=(SELECT coalesce(max(queue_order),0)+1 FROM messages WHERE branch_id=?3) WHERE id=?3",params![b.fork_message_id.map(|id|id.to_string()),b.head_message_id.map(|id|id.to_string()),b.id.to_string()]).map_err(db)?;
    }
    tx.commit().map_err(db)
}

/// Validate before cancellation. A replay is observation, never another switch.
pub(super) fn prepare_branch(
    c: &Connection,
    session: SessionId,
    action: &crate::domain::BranchAction,
    revision: u64,
) -> Result<bool> {
    use crate::domain::BranchAction;
    let request = match action {
        BranchAction::Fork { after, .. } => BranchRequest::Fork { after: *after },
        BranchAction::Regenerate {
            assistant, input, ..
        } => BranchRequest::Regenerate {
            assistant: *assistant,
            input: *input,
        },
        BranchAction::Edit { user, .. } => BranchRequest::Edit { user: *user },
        BranchAction::Select { branch_id } => {
            if branch(c, *branch_id)?.session_id != session {
                return Err(AppError::Conflict.into());
            }
            if selected(c, session)?.0 == *branch_id {
                return Ok(true);
            }
            if selected(c, session)?.1 != revision {
                return Err(AppError::Conflict.into());
            }
            return Ok(false);
        }
    };
    if replay_branch(c, session, action.id(), &request)?.is_some() {
        return Ok(true);
    }
    let (current, actual) = selected(c, session)?;
    if actual != revision {
        return Err(AppError::Conflict.into());
    }
    let head = branch(c, current)?.head_message_id;
    let target = match action {
        BranchAction::Fork { after, .. } => *after,
        BranchAction::Regenerate { assistant, .. } => {
            let output = message_header(c, *assistant)?;
            if output.role != Role::Assistant
                || output.kind != MessageKind::Normal
                || output.reply_to.is_none()
            {
                return Err(AppError::Conflict.into());
            }
            Some(*assistant)
        }
        BranchAction::Edit { user, .. } => {
            let input = message_header(c, *user)?;
            if input.role != Role::User
                || input.source.is_some()
                || !matches!(input.queue, Some(Delivery::Claimed { .. }))
            {
                return Err(AppError::Conflict.into());
            }
            Some(*user)
        }
        BranchAction::Select { .. } => None,
    };
    if let Some(target) = target {
        if !is_ancestor(c, session, head, target)? {
            return Err(AppError::Conflict.into());
        }
    }
    Ok(false)
}
