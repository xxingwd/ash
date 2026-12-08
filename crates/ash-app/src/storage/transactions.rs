//! Trusted transactions for the target Turn/Item store.
//!
//! These functions never open a path, schedule work, grant permission, or recover
//! an execution. The caller owns the connection and admission authority. They are
//! the storage boundary for Turn/Item operations, not an alternative App Runtime.
use super::{db, decode, encode, id, integer, query, turns};
use crate::{Project, Session};
use ash_core::{
    AppError, AshError, BranchId, Content, Input, InputMode, Item, ItemBody, ItemId, ItemSummary,
    MessageContent, MessageSource, QueueOrder, Reference, Submission, ToolProgress, Turn,
    TurnBranch, TurnCursor, TurnHead, TurnId, TurnKind, TurnResult, TurnState, Usage,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::collections::HashSet;

type Result<T> = std::result::Result<T, AshError>;

/// Immutable submission facts; a Pending row is not permission to start work.
#[derive(Debug, Clone)]
pub struct SubmissionRequest {
    pub branch_id: BranchId,
    pub item_id: ItemId,
    /// Allocation proposal for the first submission. Existing Item retries return
    /// its current owner even when their original Pending turn was consumed.
    pub turn_id: TurnId,
    pub input: Input,
    pub source: MessageSource,
    pub mode: InputMode,
    pub reply_to: Option<Reference>,
    pub created_at: String,
}

/// Admission supplied by the Store after its durable permission checks.
#[derive(Debug, Clone, Copy)]
pub enum Admission {
    /// Only Followup/Steer may start; passive input cannot wake a session.
    Queued,
    /// Prefer Followup/Steer; only otherwise admit an Inject input.
    Resume,
}

// Queue queries alias the first input as `i`. Resume permits passive Inject,
// but only after eligible Followup/Steer inputs in the selected branch.
pub(super) const INJECT_PRIORITY: &str =
    "json_extract(i.body,'$.submission.original_mode')='inject'";

pub(super) fn eligible_input(resume: &str) -> String {
    format!(
        "(json_extract(i.body,'$.submission.original_mode') IN ('followup','steer') OR (({resume}) AND {INJECT_PRIORITY})) AND {}",
        super::bots::CHANNEL_INPUT_HAS_LIVE_ROUTE
    )
}

/// One durability boundary. Usage is cumulative, and positions are compare-and-swap.
#[derive(Debug, Clone)]
pub struct Confirmation {
    pub expected_next_position: u64,
    pub items: Vec<Item>,
    pub consume: Vec<ItemId>,
    /// Explicit model-projection acknowledgement, never a provider delivery receipt.
    /// Baseline confirmation alone must not set this flag.
    pub accept_initial: bool,
    pub usage: Usage,
}

fn transaction(c: &mut Connection) -> Result<Transaction<'_>> {
    let enabled: bool = c
        .pragma_query_value(None, "foreign_keys", |row| row.get(0))
        .map_err(db)?;
    if !enabled {
        return Err(db("target transactions require foreign_keys=ON"));
    }
    c.transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db)
}

/// Initialize an explicitly supplied empty database for one ordinary root session.
/// Existing databases are rejected before any schema or recovery writes.
pub fn initialize(c: &mut Connection, project: &Project, session: &Session) -> Result<()> {
    let occupied: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name NOT LIKE 'sqlite_%')",
            [],
            |row| row.get(0),
        )
        .map_err(db)?;
    let version: i64 = c
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(db)?;
    if occupied || version != 0 {
        return Err(AppError::Conflict.into());
    }
    if session.project_id != project.id
        || session.parent_id.is_some()
        || session.root_id != session.id
        || session.archived
        || project.archived
    {
        return Err(AppError::Conflict.into());
    }
    let config = encode(&session.config)?;
    let origin = session.origin.as_ref().map(encode).transpose()?;
    let decoded_config: ash_agent::AgentConfig = serde_json::from_str(&config).map_err(db)?;
    let decoded_origin: Option<crate::Origin> = origin
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(db)?;
    if decoded_config != session.config || decoded_origin != session.origin {
        return Err(db("base session data or selected branch is inconsistent"));
    }
    c.execute_batch("PRAGMA foreign_keys=ON;").map_err(db)?;
    let tx = transaction(c)?;
    ash_migrate::initialize_schema(&tx).map_err(db)?;
    tx.execute_batch("PRAGMA defer_foreign_keys=ON;")
        .map_err(db)?;
    tx.execute(
        "INSERT INTO projects(id,directory,name,archived,sort_order) VALUES(?1,?2,?3,?4,0)",
        params![
            project.id.to_string(),
            project
                .directory
                .to_str()
                .ok_or_else(|| db("non-UTF-8 project path"))?,
            project.name,
            project.archived
        ],
    )
    .map_err(db)?;
    tx.execute("INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,title,config,archived,revision,origin,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",params![session.id.to_string(),session.project_id.to_string(),session.parent_id.map(|id| id.to_string()),session.root_id.to_string(),session.selected_branch_id.to_string(),session.name,session.title,config,session.archived,integer(session.revision)?,origin,session.created_at,session.updated_at]).map_err(db)?;
    tx.execute(
        "INSERT INTO session_workspaces(session_id,project_id) VALUES(?1,?2)",
        params![session.id.to_string(), project.id.to_string()],
    )
    .map_err(db)?;
    tx.execute(
        "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,?3,1)",
        params![
            session.selected_branch_id.to_string(),
            session.id.to_string(),
            encode(&serde_json::json!({"kind":"root"}))?
        ],
    )
    .map_err(db)?;
    tx.commit().map_err(db)
}

/// Read one execution identity without recovering it or modifying its state.
pub fn get_turn(c: &Connection, turn_id: TurnId) -> Result<Turn> {
    c.query_row(
        "SELECT * FROM turns WHERE id=?1",
        [turn_id.to_string()],
        turns::turn_row,
    )
    .optional()
    .map_err(db)?
    .ok_or_else(|| AppError::NotFound.into())
}
/// Read one canonical item, restoring image bytes from its BLOB records.
pub fn get_item(c: &Connection, item_id: ItemId) -> Result<Item> {
    turns::read_item(c, item_id)
}
/// Read a turn's confirmed items in receive order. This is not a Web overview API.
pub fn items(c: &Connection, turn_id: TurnId) -> Result<Vec<Item>> {
    get_turn(c, turn_id)?;
    query(
        c,
        "SELECT id FROM items WHERE turn_id=?1 ORDER BY position",
        [turn_id.to_string()],
        |row| id(row, "id"),
    )?
    .into_iter()
    .map(|id| get_item(c, id))
    .collect()
}
/// Read a branch and its fixed or live head without modifying selection.
pub fn get_branch(c: &Connection, branch_id: BranchId) -> Result<TurnBranch> {
    branch(c, branch_id)
}

fn branch(c: &Connection, branch_id: BranchId) -> Result<TurnBranch> {
    c.query_row(
        "SELECT * FROM branches WHERE id=?1",
        [branch_id.to_string()],
        turns::branch_row,
    )
    .optional()
    .map_err(db)?
    .ok_or_else(|| AppError::NotFound.into())
}
fn writable(c: &Connection, branch: &TurnBranch) -> Result<()> {
    let allowed:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM sessions s JOIN projects p ON p.id=s.project_id WHERE s.id=?1 AND s.selected_branch_id=?2 AND s.archived=0 AND p.archived=0)",params![branch.session_id.to_string(),branch.id.to_string()],|row|row.get(0)).map_err(db)?;
    if allowed {
        Ok(())
    } else {
        Err(AppError::Conflict.into())
    }
}
fn set_state(c: &Connection, turn: &Turn) -> Result<()> {
    c.execute(
        "UPDATE turns SET state=?2 WHERE id=?1",
        params![turn.id.to_string(), encode(&turn.state)?],
    )
    .map_err(db)?;
    Ok(())
}
fn content(input: &Input) -> Vec<MessageContent> {
    input
        .content
        .iter()
        .map(|content| match content {
            Content::Text(text) => MessageContent::Text { text: text.clone() },
            Content::Image { media_type, data } => MessageContent::Image {
                media_type: media_type.clone(),
                data: data.clone(),
                alt: None,
            },
        })
        .collect()
}

struct ExistingSubmissionHeader {
    session: String,
    source: Option<String>,
    branch: Option<String>,
    mode: Option<String>,
    reply: Option<String>,
}

/// Check immutable submission identity without loading image BLOBs.
/// Returns false for a missing item and Conflict for an existing mismatched header.
pub fn submission_header(c: &Connection, request: &SubmissionRequest) -> Result<bool> {
    let header = c.query_row(
        "SELECT session_id,json_extract(body,'$.source'),json_extract(body,'$.submission.original_branch_id'),json_extract(body,'$.submission.original_mode'),json_extract(body,'$.reply_to') FROM items WHERE id=?1",
        [request.item_id.to_string()],
        |row| Ok(ExistingSubmissionHeader {session:row.get(0)?,source:row.get(1)?,branch:row.get(2)?,mode:row.get(3)?,reply:row.get(4)?}),
    ).optional().map_err(db)?;
    let Some(header) = header else {
        return Ok(false);
    };
    let owner = branch_id_session(c, request.branch_id)?;
    let source: Option<MessageSource> = header.source.map(decode).transpose().map_err(db)?;
    let reply: Option<Reference> = header.reply.map(decode).transpose().map_err(db)?;
    if header.session != owner.to_string()
        || header.branch.as_deref() != Some(request.branch_id.to_string().as_str())
        || header.mode.as_deref() != Some(encode(&request.mode)?.trim_matches('"'))
        || source.as_ref() != Some(&request.source)
        || reply != request.reply_to
    {
        return Err(AppError::Conflict.into());
    }
    Ok(true)
}
fn branch_id_session(c: &Connection, id: BranchId) -> Result<ash_core::SessionId> {
    Ok(branch(c, id)?.session_id)
}

/// Atomically create the first input and Pending turn, or replay its canonical item.
pub fn submit(c: &mut Connection, request: &SubmissionRequest) -> Result<Item> {
    let tx = transaction(c)?;
    let item = submit_in(&tx, request)?;
    tx.commit().map_err(db)?;
    Ok(item)
}

fn validate_submission_input(request: &SubmissionRequest) -> Result<()> {
    if request.input.is_empty()
        && matches!(
            request.source,
            MessageSource::AgentFinished { .. } | MessageSource::RequestCancelled { .. }
        )
    {
        if request.input.byte_len() > ash_core::MAX_INPUT_BYTES {
            return Err(AppError::PayloadTooLarge.into());
        }
        return request.input.content.iter().try_for_each(Content::validate);
    }
    request.input.validate()
}

/// Submit within the caller's transaction so host facts and ingress commit together.
pub fn submit_in(tx: &Transaction<'_>, request: &SubmissionRequest) -> Result<Item> {
    validate_submission_input(request)?;
    submit_checked_in(tx, request).map(|(item, _)| item)
}

/// The caller has already validated the input. Returns whether the item is new.
pub(super) fn submit_checked_in(
    tx: &Transaction<'_>,
    request: &SubmissionRequest,
) -> Result<(Item, bool)> {
    let source_valid = match request.source {
        MessageSource::Assistant => false,
        MessageSource::RequestCancelled { .. } => request.mode == InputMode::Inject,
        MessageSource::AgentFinished { .. } => {
            matches!(request.mode, InputMode::Followup | InputMode::Inject)
        }
        _ => true,
    };
    if !source_valid {
        return Err(AppError::Conflict.into());
    }
    let branch = branch(tx, request.branch_id)?;
    if submission_header(tx, request)? {
        let item = get_item(tx, request.item_id)?;
        let same = matches!(&item.body,ItemBody::Message {source,content:body,submission:Some(submission),reply_to} if item.session_id==branch.session_id && submission.original_branch_id==request.branch_id && submission.original_mode==request.mode && source==&request.source && body==&content(&request.input) && reply_to==&request.reply_to);
        if !same {
            return Err(AppError::Conflict.into());
        }
        return Ok((item, false));
    }
    writable(tx, &branch)?;
    let occupied: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM turns WHERE id=?1)",
            [request.turn_id.to_string()],
            |row| row.get(0),
        )
        .map_err(db)?;
    if occupied {
        return Err(AppError::Conflict.into());
    }
    let turn = Turn {
        id: request.turn_id,
        session_id: branch.session_id,
        branch_id: branch.id,
        created_at: request.created_at.clone(),
        state: TurnState::Pending {
            first_item: request.item_id,
        },
    };
    let item = Item {
        id: request.item_id,
        session_id: branch.session_id,
        turn_id: turn.id,
        position: 0,
        body: ItemBody::Message {
            source: request.source.clone(),
            content: content(&request.input),
            submission: Some(Submission {
                original_branch_id: branch.id,
                original_mode: request.mode,
                queue_order: branch.next_queue,
                created_at: request.created_at.clone(),
            }),
            reply_to: request.reply_to.clone(),
        },
        provider: None,
    };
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
    turns::insert_item(tx, &item)?;
    let next = branch
        .next_queue
        .0
        .checked_add(1)
        .ok_or(AppError::Conflict)?;
    tx.execute(
        "UPDATE branches SET next_queue=?2 WHERE id=?1",
        params![branch.id.to_string(), integer(next)?],
    )
    .map_err(db)?;
    tx.execute("UPDATE sessions SET revision=revision+1,updated_at=CASE WHEN ?2='inject' OR updated_at>=?3 THEN updated_at ELSE ?3 END WHERE id=?1",params![branch.session_id.to_string(),encode(&request.mode)?.trim_matches('"'),request.created_at]).map_err(db)?;
    super::dispatch::ingress(tx, branch.session_id, &request.source, request.mode)?;
    Ok((item, true))
}

/// The Pending turns themselves are the queue; there is no delivery ledger.
pub fn pending(c: &Connection, branch_id: BranchId) -> Result<Vec<Turn>> {
    branch(c, branch_id)?;
    query(c,"SELECT t.* FROM turns t JOIN items i ON i.id=t.first_item_id WHERE t.branch_id=?1 AND t.state_kind='pending' ORDER BY json_extract(i.body,'$.submission.queue_order')",[branch_id.to_string()],turns::turn_row)
}

/// Bind the history parent and enter Running only with explicit caller admission.
pub fn admit(
    c: &mut Connection,
    branch_id: BranchId,
    permission: Admission,
    at: &str,
) -> Result<Option<Turn>> {
    let tx = transaction(c)?;
    let result = admit_in(&tx, branch_id, permission, at)?;
    tx.commit().map_err(db)?;
    Ok(result)
}

/// Admit a pending turn inside the caller-owned transaction.
pub fn admit_in(
    tx: &Transaction<'_>,
    branch_id: BranchId,
    permission: Admission,
    at: &str,
) -> Result<Option<Turn>> {
    let branch = branch(tx, branch_id)?;
    writable(tx, &branch)?;
    let active: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM turns WHERE session_id=?1 AND state_kind='running')",
            [branch.session_id.to_string()],
            |row| row.get(0),
        )
        .map_err(db)?;
    if active {
        return Err(AppError::Busy.into());
    }
    let sql = format!(
        "SELECT t.* FROM turns t JOIN items i ON i.id=t.first_item_id AND i.turn_id=t.id
         WHERE t.branch_id=:branch AND t.state_kind='pending'
         AND {} ORDER BY {INJECT_PRIORITY},
         json_extract(i.body,'$.submission.queue_order') LIMIT 1",
        eligible_input(":resume"),
    );
    let selected = tx
        .query_row(
            &sql,
            rusqlite::named_params! {
                ":branch": branch_id.to_string(), ":resume": matches!(permission,Admission::Resume),
            },
            turns::turn_row,
        )
        .optional()
        .map_err(db)?;
    let Some(mut turn) = selected else {
        return Ok(None);
    };
    let parent = match branch.head {
        None => None,
        Some(TurnHead::Fixed { cursor }) => Some(cursor),
        Some(TurnHead::Running { .. }) => return Err(AppError::Busy.into()),
    };
    turn.state = TurnState::Running {
        execution: TurnKind::Conversation,
        parent,
        started_at: at.into(),
        usage: Usage::default(),
        consumed_through: None,
    };
    set_state(tx, &turn)?;
    tx.execute(
        "UPDATE branches SET head=?2 WHERE id=?1",
        params![
            branch.id.to_string(),
            encode(&TurnHead::Running { turn_id: turn.id })?
        ],
    )
    .map_err(db)?;
    super::branch_order::advance_in(tx, turn.id)?;
    tx.execute(
        "UPDATE sessions SET revision=revision+1 WHERE id=?1",
        [turn.session_id.to_string()],
    )
    .map_err(db)?;
    Ok(Some(turn))
}

/// Start an explicitly requested standalone compaction without inventing a user item.
pub fn compact(
    c: &mut Connection,
    branch_id: BranchId,
    turn_id: TurnId,
    at: &str,
    revision: Option<u64>,
) -> Result<Turn> {
    let tx = transaction(c)?;
    let turn = compact_in(&tx, branch_id, turn_id, at, revision)?;
    tx.commit().map_err(db)?;
    Ok(turn)
}

/// Create a standalone compaction within the caller-owned transaction.
pub fn compact_in(
    tx: &Transaction<'_>,
    branch_id: BranchId,
    turn_id: TurnId,
    at: &str,
    revision: Option<u64>,
) -> Result<Turn> {
    let branch = branch(tx, branch_id)?;
    writable(tx, &branch)?;
    let owner = super::get_session(tx, branch.session_id)?;
    if revision.is_some_and(|revision| revision != owner.revision) {
        return Err(AppError::Conflict.into());
    }
    let workspace = super::workspaces::project_in(tx, owner.id)?;
    if !super::bots::workspace_allowed(tx, owner.root_id, workspace)? {
        return Err(AppError::Forbidden.into());
    }
    if super::queued_count(tx, owner.id)? > 0 {
        return Err(AppError::Busy.into());
    }
    let active: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM turns WHERE session_id=?1 AND state_kind='running')",
            [branch.session_id.to_string()],
            |row| row.get(0),
        )
        .map_err(db)?;
    if active {
        return Err(AppError::Busy.into());
    }
    let parent = match branch.head {
        None => None,
        Some(TurnHead::Fixed { cursor }) => Some(cursor),
        Some(TurnHead::Running { .. }) => return Err(AppError::Busy.into()),
    };
    let turn = Turn {
        id: turn_id,
        session_id: branch.session_id,
        branch_id,
        created_at: at.into(),
        state: TurnState::Running {
            execution: TurnKind::Compaction,
            parent,
            started_at: at.into(),
            usage: Usage::default(),
            consumed_through: None,
        },
    };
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
    tx.execute(
        "UPDATE branches SET head=?2 WHERE id=?1",
        params![
            branch.id.to_string(),
            encode(&TurnHead::Running { turn_id })?
        ],
    )
    .map_err(db)?;
    super::branch_order::advance_in(tx, turn.id)?;
    tx.execute(
        "UPDATE sessions SET revision=revision+1 WHERE id=?1",
        [turn.session_id.to_string()],
    )
    .map_err(db)?;
    Ok(turn)
}

/// Withdraw without deleting content, inventing usage, or changing original submission facts.
pub fn withdraw(c: &mut Connection, item_id: ItemId, at: &str) -> Result<Item> {
    let tx = transaction(c)?;
    let item = get_item(&tx, item_id)?;
    if !matches!(
        &item.body,
        ItemBody::Message {
            source: MessageSource::User,
            submission: Some(_),
            ..
        }
    ) {
        return Err(AppError::Forbidden.into());
    }
    let mut turn = get_turn(&tx, item.turn_id)?;
    match turn.state {
        TurnState::Pending { first_item } if first_item == item.id => {
            turn.state = TurnState::Withdrawn {
                first_item,
                at: at.into(),
            };
            set_state(&tx, &turn)?;
        }
        TurnState::Withdrawn { first_item, .. } if first_item == item.id => {
            tx.commit().map_err(db)?;
            return Ok(item);
        }
        _ => return Err(AppError::Busy.into()),
    }
    tx.execute(
        "UPDATE sessions SET revision=revision+1 WHERE id=?1",
        [turn.session_id.to_string()],
    )
    .map_err(db)?;
    tx.commit().map_err(db)?;
    Ok(item)
}

fn next_position(c: &Connection, turn_id: TurnId) -> Result<u64> {
    let next: i64 = c
        .query_row(
            "SELECT coalesce(max(position)+1,0) FROM items WHERE turn_id=?1",
            [turn_id.to_string()],
            |row| row.get(0),
        )
        .map_err(db)?;
    next.try_into().map_err(db)
}
fn running_head(c: &Connection, turn: &Turn) -> Result<()> {
    let branch = branch(c, turn.branch_id)?;
    // Archive revokes future admission, not durability of an already-running turn.
    if branch.session_id != turn.session_id {
        return Err(AppError::Conflict.into());
    }
    if branch.head != Some(TurnHead::Running { turn_id: turn.id }) {
        return Err(AppError::Conflict.into());
    }
    Ok(())
}
fn confirmable(item: &Item) -> bool {
    match &item.body {
        ItemBody::Message {
            source: MessageSource::Assistant,
            submission: None,
            ..
        } => true,
        ItemBody::Message { .. } => false,
        ItemBody::Tool { progress, .. } => matches!(progress, ToolProgress::Finished { .. }),
        ItemBody::Summary { progress } => !matches!(progress, ItemSummary::Running { .. }),
        _ => true,
    }
}

fn validate_output(c: &Connection, turn: &Turn, item: &Item) -> Result<()> {
    if !confirmable(item) {
        return Err(AppError::Conflict.into());
    }
    match &item.body {
        ItemBody::Message { content, .. } => {
            for part in content {
                if let MessageContent::Image {
                    media_type, data, ..
                } = part
                {
                    Content::Image {
                        media_type: media_type.clone(),
                        data: data.clone(),
                    }
                    .validate()?;
                }
            }
        }
        ItemBody::Tool {
            progress: ToolProgress::Finished {
                result: Ok(output), ..
            },
            ..
        } => {
            for attachment in &output.attachments {
                attachment.validate()?;
            }
        }
        ItemBody::Summary {
            progress: ItemSummary::Finished { covered, .. },
        } => {
            let valid = match *covered {
                TurnCursor::ThroughItem { turn_id, item_id } if turn_id == turn.id => {
                    let covered = get_item(c, item_id)?;
                    covered.turn_id == turn.id && covered.position < item.position
                }
                _ => ancestor_contains(c, turn, *covered)?,
            };
            if !valid {
                return Err(AppError::Conflict.into());
            }
        }
        _ => {}
    }
    Ok(())
}

fn ancestor_contains(c: &Connection, turn: &Turn, target: TurnCursor) -> Result<bool> {
    let mut current = match turn.state {
        TurnState::Running { parent, .. } | TurnState::Finished { parent, .. } => parent,
        _ => return Ok(false),
    };
    let mut visited = HashSet::new();
    while let Some(cursor) = current {
        let (turn_id, limit) = match cursor {
            TurnCursor::EndOfTurn { turn_id } => (turn_id, None),
            TurnCursor::ThroughItem { turn_id, item_id } => {
                let item = get_item(c, item_id)?;
                if item.turn_id != turn_id {
                    return Err(AppError::Conflict.into());
                }
                (turn_id, Some(item.position))
            }
        };
        if !visited.insert(turn_id) {
            return Err(AppError::Conflict.into());
        }
        let ancestor = get_turn(c, turn_id)?;
        if ancestor.session_id != turn.session_id {
            return Err(AppError::Conflict.into());
        }
        let matches = match target {
            TurnCursor::EndOfTurn { turn_id: target_id } => {
                target_id == turn_id
                    && limit.is_none()
                    && matches!(ancestor.state, TurnState::Finished { .. })
            }
            TurnCursor::ThroughItem {
                turn_id: target_id,
                item_id,
            } if target_id == turn_id => {
                let item = get_item(c, item_id)?;
                item.session_id == turn.session_id
                    && item.turn_id == turn_id
                    && limit.is_none_or(|last| item.position <= last)
            }
            _ => false,
        };
        if matches {
            return Ok(true);
        }
        current = match ancestor.state {
            TurnState::Running { parent, .. } | TurnState::Finished { parent, .. } => parent,
            _ => return Err(AppError::Conflict.into()),
        };
    }
    Ok(false)
}

/// Move accepted inputs, append confirmed output and update usage/checkpoint in one transaction.
/// No provider acceptance or price is inferred from this acknowledgement.
pub fn confirm(c: &mut Connection, turn_id: TurnId, batch: &Confirmation) -> Result<Turn> {
    confirm_promoted(c, turn_id, batch, &HashSet::new())
}

/// Confirm with Followup items pinned by the owning Runtime for this exact batch.
pub fn confirm_promoted(
    c: &mut Connection,
    turn_id: TurnId,
    batch: &Confirmation,
    promoted: &HashSet<ItemId>,
) -> Result<Turn> {
    let tx = transaction(c)?;
    let result = confirm_in(&tx, turn_id, batch, promoted)?;
    tx.commit().map_err(db)?;
    Ok(result)
}

/// Confirm inside the caller-owned transaction.
pub fn confirm_in(
    tx: &Transaction<'_>,
    turn_id: TurnId,
    batch: &Confirmation,
    promoted: &HashSet<ItemId>,
) -> Result<Turn> {
    if promoted.iter().any(|id| !batch.consume.contains(id)) {
        return Err(AppError::Conflict.into());
    }
    let mut turn = get_turn(tx, turn_id)?;
    running_head(tx, &turn)?;
    let TurnState::Running {
        usage,
        consumed_through,
        ..
    } = &turn.state
    else {
        return Err(AppError::Conflict.into());
    };
    if batch.expected_next_position != next_position(tx, turn_id)? || !batch.usage.covers(*usage) {
        return Err(AppError::Conflict.into());
    }
    let mut consumed = *consumed_through;
    if batch.accept_initial {
        let initial: ItemId = tx
            .query_row(
                "SELECT id FROM items WHERE turn_id=?1 AND position=0",
                [turn.id.to_string()],
                |row| id(row, "id"),
            )
            .map_err(db)?;
        let first = get_item(tx, initial)?;
        if !matches!(
            first.body,
            ItemBody::Message {
                submission: Some(_),
                ..
            }
        ) {
            return Err(AppError::Conflict.into());
        }
        consumed = consumed.or(Some(initial));
    }
    if !batch.consume.is_empty() && consumed.is_none() {
        return Err(AppError::Conflict.into());
    }
    let mut unique = HashSet::new();
    for (offset, id) in batch.consume.iter().enumerate() {
        if !unique.insert(*id) {
            return Err(AppError::Conflict.into());
        }
        let item = get_item(tx, *id)?;
        let pending = get_turn(tx, item.turn_id)?;
        if item.session_id != turn.session_id
            || pending.branch_id != turn.branch_id
            || item.position != 0
            || pending.state
                != (TurnState::Pending {
                    first_item: item.id,
                })
            || !matches!(&item.body,ItemBody::Message {submission:Some(submission),..} if submission.original_branch_id==turn.branch_id && (matches!(submission.original_mode,InputMode::Steer|InputMode::Inject) || (submission.original_mode==InputMode::Followup && promoted.contains(&item.id))))
        {
            return Err(AppError::Conflict.into());
        }
        let position = batch
            .expected_next_position
            .checked_add(offset as u64)
            .ok_or(AppError::Conflict)?;
        tx.execute(
            "UPDATE items SET turn_id=?2,position=?3 WHERE id=?1",
            params![item.id.to_string(), turn.id.to_string(), integer(position)?],
        )
        .map_err(db)?;
        tx.execute("DELETE FROM turns WHERE id=?1", [pending.id.to_string()])
            .map_err(db)?;
        consumed = Some(item.id);
    }
    let output_start = batch
        .expected_next_position
        .checked_add(batch.consume.len() as u64)
        .ok_or(AppError::Conflict)?;
    for (offset, item) in batch.items.iter().enumerate() {
        if item.turn_id != turn.id
            || item.session_id != turn.session_id
            || item.position
                != output_start
                    .checked_add(offset as u64)
                    .ok_or(AppError::Conflict)?
            || !confirmable(item)
        {
            return Err(AppError::Conflict.into());
        }
        validate_output(tx, &turn, item)?;
        turns::insert_item(tx, item)?;
    }
    let TurnState::Running {
        usage,
        consumed_through,
        ..
    } = &mut turn.state
    else {
        return Err(AppError::Conflict.into());
    };
    *usage = batch.usage;
    *consumed_through = consumed;
    set_state(tx, &turn)?;
    tx.execute(
        "UPDATE sessions SET revision=revision+1 WHERE id=?1",
        [turn.session_id.to_string()],
    )
    .map_err(db)?;
    Ok(turn)
}

/// Record one terminal result. Reopening the database never calls this implicitly.
pub fn finish(
    c: &mut Connection,
    turn_id: TurnId,
    result: TurnResult,
    usage: Usage,
    at: &str,
) -> Result<Turn> {
    let tx = transaction(c)?;
    let turn = finish_in(&tx, turn_id, result, usage, at)?;
    tx.commit().map_err(db)?;
    Ok(turn)
}

/// Finish inside the caller-owned transaction.
pub fn finish_in(
    tx: &Transaction<'_>,
    turn_id: TurnId,
    result: TurnResult,
    usage: Usage,
    at: &str,
) -> Result<Turn> {
    let mut turn = get_turn(tx, turn_id)?;
    let TurnState::Running {
        execution,
        parent,
        started_at,
        usage: previous,
        consumed_through,
    } = &turn.state
    else {
        if matches!(&turn.state,TurnState::Finished {result:old,usage:old_usage,started_at,finished_at,..} if *old==result && *old_usage==usage && finished_at==at.max(started_at.as_str()))
        {
            return Ok(turn);
        }
        return Err(AppError::Conflict.into());
    };
    running_head(tx, &turn)?;
    if !usage.covers(*previous) {
        return Err(AppError::Conflict.into());
    }
    turn.state = TurnState::Finished {
        execution: *execution,
        parent: *parent,
        started_at: started_at.clone(),
        finished_at: at.max(started_at.as_str()).into(),
        result,
        usage,
        consumed_through: *consumed_through,
    };
    set_state(tx, &turn)?;
    tx.execute(
        "UPDATE branches SET head=?2 WHERE id=?1",
        params![
            turn.branch_id.to_string(),
            encode(&TurnHead::Fixed {
                cursor: TurnCursor::EndOfTurn { turn_id: turn.id }
            })?
        ],
    )
    .map_err(db)?;
    tx.execute(
        "UPDATE sessions SET revision=revision+1 WHERE id=?1",
        [turn.session_id.to_string()],
    )
    .map_err(db)?;
    Ok(turn)
}

#[path = "turn_history.rs"]
mod turn_history;
pub use turn_history::{
    copy_in, cursor_visible, edit, edit_in, fork, fork_in, history, recover, recover_in,
    regenerate, regenerate_in,
};
