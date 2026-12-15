//! Preserve unpositioned inputs and first-submission receipts in the candidate transaction.
use super::flat_session_plan::{Item, Placement, Plan};
use ash_core::{
    BranchId, Content, Input, InputMode, ItemBody, ItemId, MessageContent, MessageSource,
    Reference, SessionId, StopReason, Submission, TurnId, TurnKind, TurnResult, TurnState,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const PREVIEW_TEXT_BYTES: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("no equivalent Item representation for submission {0}")]
    Submission(ItemId),
    #[error("legacy first-submission receipt does not match input for session {0}")]
    Start(SessionId),
    #[error("staged submission differs from source Item {0}")]
    Readback(ItemId),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
type Result<T> = std::result::Result<T, Error>;

struct Message<'a> {
    body: Value,
    preview: Value,
    input: Input,
    submission: &'a Submission,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct AgentReport {
    session_id: SessionId,
    execution_id: TurnId,
    result: AgentResult,
    #[serde(skip)]
    removed: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum AgentResult {
    Done,
    MaxTokens,
    Cancelled,
    Interrupted,
}

/// V47 already delivered these messages. Never synthesize content or delivery
/// from the child's terminal state; use the exact existing parent submission.
pub(super) fn plan_agent_reports(source: &Connection, plan: &mut Plan) -> Result<()> {
    let mut session =
        source.prepare_cached("SELECT parent_id,root_id FROM sessions WHERE id=?1")?;
    let mut turn = source.prepare_cached("SELECT * FROM turns WHERE id=?1")?;
    for (&id, item) in &plan.items {
        let ItemBody::Message {
            source: MessageSource::AgentFinished { execution, result },
            submission: Some(submission),
            reply_to: None,
            ..
        } = &item.body
        else {
            continue;
        };
        let invalid = || Error::Submission(id);
        let parent = plan.branches[&item.owner].session;
        if id
            != ItemId::from(Uuid::new_v5(
                &Uuid::NAMESPACE_OID,
                format!("ash.agent_finished/{}", execution.turn_id).as_bytes(),
            ))
            || execution.session_id == parent
            || submission.original_mode != InputMode::Inject
        {
            return Err(invalid());
        }
        let owner = session
            .query_row([execution.session_id.to_string()], |r| {
                Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?;
        let execution_row = turn
            .query_row(
                [execution.turn_id.to_string()],
                super::turn_storage::turn_row,
            )
            .optional()?;
        let removed = match (owner, execution_row) {
            (Some((Some(owner), root)), Some(child))
                if owner == parent.to_string()
                    && root == owner
                    && child.session_id == execution.session_id
                    && plan.ends.contains_key(&execution.turn_id)
                    && matches!(&child.state, TurnState::Finished {execution: TurnKind::Conversation, result:actual,..} if actual==result) =>
            {
                false
            }
            (None, None) => true,
            _ => return Err(invalid()),
        };
        let result = match result {
            TurnResult::Stopped(StopReason::EndTurn) => AgentResult::Done,
            TurnResult::Stopped(StopReason::MaxTokens) => AgentResult::MaxTokens,
            TurnResult::Cancelled => AgentResult::Cancelled,
            TurnResult::Interrupted => AgentResult::Interrupted,
            _ => return Err(invalid()),
        };
        plan.agent_reports.insert(
            id,
            AgentReport {
                session_id: execution.session_id,
                execution_id: execution.turn_id,
                result,
                removed,
            },
        );
    }
    Ok(())
}

/// Cross-session references cannot be checked while spans are written in
/// parent order. Check the original branch and location after both phases.
pub(super) fn audit_agent_origins(tx: &Transaction<'_>, plan: &Plan) -> Result<()> {
    let mut check = tx.prepare_cached(
        "SELECT 1 FROM items WHERE id=?1 AND session_id=?2 AND branch_id=?3
         AND kind=?4 AND visibility='public' AND position IS ?5 AND withdrawn_at IS ?6",
    )?;
    for (&id, item) in &plan.items {
        let ItemBody::Message {
            source:
                MessageSource::Agent {
                    source: Reference::Item { target },
                },
            submission: Some(_),
            ..
        } = &item.body
        else {
            continue;
        };
        let original = plan
            .items
            .get(&target.item_id)
            .ok_or(Error::Submission(id))?;
        let (pos, withdrawn) = match &original.placement {
            Placement::Positioned { cut, .. } => (Some(cut.1), None),
            Placement::Pending { .. } => (None, None),
            Placement::Withdrawn { at } => (None, Some(at.as_str())),
        };
        let kind = match original.body {
            ItemBody::Message { .. } => "message",
            ItemBody::Tool { .. } => "tool",
            _ => return Err(Error::Readback(id)),
        };
        if !check.exists(params![
            target.item_id.to_string(),
            target.session_id.to_string(),
            original.owner.to_string(),
            kind,
            pos,
            withdrawn
        ])? {
            return Err(Error::Readback(id));
        }
    }
    for report in plan.agent_reports.values().filter(|report| report.removed) {
        // The child's historical identity must not resolve to a newly created session.
        tx.execute(
            "INSERT INTO session_tombstones(session_id) VALUES(?1) ON CONFLICT DO NOTHING",
            [report.session_id.to_string()],
        )?;
    }
    Ok(())
}

fn message<'a>(
    tx: &Transaction<'_>,
    plan: &Plan,
    id: ItemId,
    item: &'a Item,
) -> Result<Message<'a>> {
    let invalid = || Error::Submission(id);
    let ItemBody::Message {
        source,
        content,
        submission: Some(submission),
        reply_to: None,
    } = &item.body
    else {
        return Err(invalid());
    };
    let source_fields = match source {
        MessageSource::User => json!({"source":"user"}),
        MessageSource::ScheduledTask {
            schedule_id,
            scheduled_at,
        } => {
            json!({"source":"scheduled_task","schedule_id":schedule_id,"scheduled_at":scheduled_at})
        }
        MessageSource::Agent {
            source: Reference::Item { target },
        } => {
            let sender = plan.items.get(&target.item_id).ok_or_else(invalid)?;
            let valid_slot = match &sender.body {
                ItemBody::Message { content, .. } => target.content_index.is_none_or(|index| {
                    usize::try_from(index).is_ok_and(|index| index < content.len())
                }),
                ItemBody::Tool { .. } => {
                    target.content_index.is_none()
                        && matches!(sender.placement, Placement::Positioned { .. })
                }
                _ => false,
            };
            if plan.branches[&sender.owner].session != target.session_id || !valid_slot {
                return Err(invalid());
            }
            let found: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions sender JOIN sessions receiver ON receiver.root_id=sender.root_id
                    WHERE receiver.id=?1 AND sender.id=?2)",
                params![plan.branches[&item.owner].session.to_string(),target.session_id.to_string()],
                |row| row.get(0),
            )?;
            if !found {
                return Err(invalid());
            }
            let mut reference = json!({"session_id":target.session_id,"item_id":target.item_id});
            if let Some(index) = target.content_index {
                reference["content_index"] = json!(index);
            }
            json!({"source":"agent","origin":{"kind":"item","target":reference}})
        }
        MessageSource::Agent {
            source: Reference::Invocation { target },
        } => {
            json!({"source":"agent","origin":{"kind":"invocation","target":{
                "session_id":target.session_id,"execution_id":target.turn_id,"tool_item_id":target.tool_item_id
            }}})
        }
        MessageSource::AgentFinished { .. } => {
            json!({"source":"agent_finished","report":plan.agent_reports.get(&id).ok_or_else(invalid)?})
        }
        _ => return Err(invalid()),
    };
    if submission.original_branch_id != item.owner || content.len() > 64 {
        return Err(invalid());
    }

    let mut remaining = PREVIEW_TEXT_BYTES;
    let mut slots = Vec::with_capacity(content.len());
    let mut previews = Vec::with_capacity(content.len());
    let mut input = Input::default();
    for (index, part) in content.iter().enumerate() {
        match part {
            MessageContent::Text { text } => {
                let end = text.floor_char_boundary(remaining.min(text.len()));
                remaining -= end;
                slots.push(json!({"kind":"text","text":text}));
                previews
                    .push(json!({"kind":"text","text":&text[..end],"truncated":end < text.len()}));
                input.content.push(Content::Text(text.clone()));
            }
            MessageContent::Image {
                media_type,
                data,
                alt: None,
            } if matches!(
                source,
                MessageSource::User | MessageSource::AgentFinished { .. }
            ) =>
            {
                slots.push(json!({"kind":"image","media_type":media_type}));
                previews
                    .push(json!({"kind":"image","media_type":media_type,"content_index":index}));
                input.content.push(Content::Image {
                    media_type: media_type.clone(),
                    data: data.clone(),
                });
            }
            MessageContent::Image { .. } => return Err(invalid()),
        }
    }
    input.validate().map_err(|_| invalid())?;
    let mut body = source_fields.clone();
    body["submission"] = serde_json::to_value(submission)?;
    let mut preview = body.clone();
    body["content"] = json!(slots);
    preview["content"] = json!(previews);
    Ok(Message {
        body,
        preview,
        input,
        submission,
    })
}

/// Write the preserved submission body without installing a queue entry.
pub(super) fn stage_positioned(
    tx: &Transaction<'_>,
    plan: &Plan,
    id: ItemId,
    item: &Item,
    position: i64,
    imported_provider: Option<&str>,
) -> Result<()> {
    let message = message(tx, plan, id, item)?;
    let session = plan.branches[&item.owner].session.to_string();
    insert_input(tx, id, &session, item.owner, &message, None)?;
    tx.execute(
        "UPDATE items SET position=?2,imported_provider=?3 WHERE id=?1",
        params![id.to_string(), position, imported_provider],
    )?;
    Ok(())
}

fn insert_input(
    tx: &Transaction<'_>,
    id: ItemId,
    session: &str,
    branch: BranchId,
    message: &Message<'_>,
    withdrawn: Option<&str>,
) -> Result<()> {
    let key = id.to_string();
    tx.execute(
        "INSERT INTO items(id,session_id,branch_id,kind,visibility,body,preview,withdrawn_at)
         VALUES(?1,?2,?3,'message','public',?4,?5,?6)",
        params![
            key,
            session,
            branch.to_string(),
            message.body.to_string(),
            message.preview.to_string(),
            withdrawn
        ],
    )?;
    for (index, part) in message.input.content.iter().enumerate() {
        if let Content::Image { data, .. } = part {
            tx.execute(
                "INSERT INTO item_images VALUES(?1,?2,?3)",
                params![key, index as i64, data.as_ref()],
            )?;
        }
    }
    Ok(())
}

/// Keep the staged branch high-water marks and dispatch state untouched.
/// The caller audits cross-session references once all Items have been written.
pub(super) fn stage_unpositioned(tx: &Transaction<'_>, plan: &Plan) -> Result<usize> {
    let mut count = 0;
    for (&id, item) in &plan.items {
        let (order, withdrawn) = match &item.placement {
            Placement::Positioned { .. } => continue,
            Placement::Pending { order } => (Some(*order), None),
            Placement::Withdrawn { at } => (None, Some(at.as_str())),
        };
        if item.provider.is_some() {
            return Err(Error::Submission(id));
        }
        let message = message(tx, plan, id, item)?;
        let session = plan.branches[&item.owner].session.to_string();
        let branch = item.owner.to_string();
        let key = id.to_string();
        let body = message.body.to_string();
        let preview = message.preview.to_string();
        insert_input(tx, id, &session, item.owner, &message, withdrawn)?;
        let mode = match message.submission.original_mode {
            InputMode::Followup => "followup",
            InputMode::Steer => "steer",
            InputMode::Inject => "inject",
        };
        if let Some(order) = order {
            tx.execute("INSERT INTO queue(session_id,branch_id,queue_order,item_id,mode) VALUES(?1,?2,?3,?4,?5)",
                params![session,branch,order,key,mode])?;
        }
        let queue: Option<(i64, String)> = tx.query_row(
            "SELECT queue_order,mode FROM queue WHERE item_id=?1 AND session_id=?2 AND branch_id=?3 AND promoted_for IS NULL",
            params![key, session, branch], |r| Ok((r.get(0)?,r.get(1)?)),
        ).optional()?;
        let expected_queue = order.map(|order| (order, mode.to_owned()));
        let confirmed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM items WHERE id=?1 AND session_id=?2 AND branch_id=?3 AND kind='message'
             AND visibility='public' AND position IS NULL AND body=?4 AND preview=?5 AND withdrawn_at IS ?6)",
            params![key,session,branch,body,preview,withdrawn], |r| r.get(0),
        )?;
        if queue != expected_queue || !confirmed || !images_match(tx, id, &message.input)? {
            return Err(Error::Readback(id));
        }
        count += 1;
    }
    Ok(count)
}

fn images_match(tx: &Transaction<'_>, id: ItemId, input: &Input) -> Result<bool> {
    let mut statement = tx.prepare_cached(
        "SELECT content_index,data FROM item_images WHERE item_id=?1 ORDER BY content_index",
    )?;
    let mut rows = statement.query([id.to_string()])?;
    for (index, part) in input.content.iter().enumerate() {
        if let Content::Image { data, .. } = part {
            let Some(row) = rows.next()? else {
                return Ok(false);
            };
            if row.get::<_, i64>(0)? != index as i64
                || row.get_ref(1)?.as_blob().map_err(|_| Error::Readback(id))? != data.as_ref()
            {
                return Ok(false);
            }
        }
    }
    Ok(rows.next()?.is_none())
}

fn legacy_input_hash(input: &Input) -> Result<String> {
    let mut hash = Sha256::new();
    // Digest's Write implementation keeps expanded JSON image bytes out of memory.
    serde_json::to_writer(&mut hash, input)?;
    Ok(format!("{:x}", hash.finalize()))
}

/// Only install replay receipts after every referenced historical or queued Item
/// is staged. The legacy fingerprint must agree with the original typed Input.
pub(super) fn stage_start_receipts(
    source: &Connection,
    tx: &Transaction<'_>,
    plan: &Plan,
) -> Result<usize> {
    let mut statement = source.prepare(
        "SELECT r.session_id,r.project_id,r.model,r.branch_id,r.input_item_id,r.input_hash,s.project_id
         FROM session_starts r JOIN sessions s ON s.id=r.session_id ORDER BY r.session_id",
    )?;
    let mut rows = statement.query([])?;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        let session: SessionId = row
            .get::<_, String>(0)?
            .parse()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        if plan.excluded_channel_sessions.contains(&session) {
            continue;
        }
        let invalid = || Error::Start(session);
        let project: String = row.get(1)?;
        let model: String = row.get(2)?;
        let branch: BranchId = row.get::<_, String>(3)?.parse().map_err(|_| invalid())?;
        let id: ItemId = row.get::<_, String>(4)?.parse().map_err(|_| invalid())?;
        let hash: String = row.get(5)?;
        let original_project: String = row.get(6)?;
        let item = plan.items.get(&id).ok_or_else(invalid)?;
        if item.owner != branch
            || plan.branches[&branch].session != session
            || project != original_project
            || !matches!(
                &item.body,
                ItemBody::Message {
                    source: MessageSource::User,
                    ..
                }
            )
        {
            return Err(invalid());
        }
        let message = message(tx, plan, id, item)?;
        if message.submission.original_mode != InputMode::Followup
            || message.submission.queue_order.0 != 1
            || legacy_input_hash(&message.input)? != hash
        {
            return Err(invalid());
        }
        let branch = branch.to_string();
        let session_key = session.to_string();
        let key = id.to_string();
        let body: Option<String> = tx.query_row(
            "SELECT body FROM items WHERE id=?1 AND session_id=?2 AND branch_id=?3 AND kind='message' AND visibility='public'",
            params![key,session_key,branch], |r| r.get(0),
        ).optional()?;
        let matches_body = body
            .as_deref()
            .map(serde_json::from_str::<Value>)
            .transpose()?
            .as_ref()
            == Some(&message.body);
        if !matches_body || !images_match(tx, id, &message.input)? {
            return Err(Error::Readback(id));
        }
        tx.execute("INSERT INTO session_starts(session_id,project_id,model,branch_id,input_item_id) VALUES(?1,?2,?3,?4,?5)",
            params![session_key,project,model,branch,key])?;
        count += 1;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        flat_foundation_import, flat_schedule_import, flat_session_plan, FLAT_PREVIEW_DATABASE,
    };
    use ash_core::{ProjectId, QueueOrder};
    use std::sync::Arc;

    const AT: &str = "2026-12-01T02:03:04Z";
    const BYTES: &[u8] = &[0, 127, 128, 255];
    const SCHEDULE: Uuid = Uuid::from_u128(0x4512);
    const ROUTE: &str = "fixture/model";
    const IMPORTED_PROVIDER: &str = r#"{ "route":"fixture/model", "protocol":"fixture", "model":"model", "tools_hash":null, "data":{"marker":"old continuation"} }"#;

    fn checkpoint() -> ash_core::BudgetCheckpoint {
        ash_core::BudgetCheckpoint {
            version: 1,
            scope: ash_core::RequestScope {
                identity: "identity".into(),
                prefix_len: 2,
                prefix_hash: "prefix".into(),
            },
            estimated_input: 5,
            observed_input: 7,
        }
    }

    struct NoModel;
    impl ash_core::ModelClient for NoModel {
        fn stream(
            &self,
            _: ash_core::ModelRequest,
        ) -> std::result::Result<ash_core::ModelStream, ash_core::ProtocolError> {
            panic!("migration and replay must not authorize model calls")
        }
    }

    struct Fixture {
        source: Connection,
        session: SessionId,
        project: ProjectId,
        selected: BranchId,
        hidden: BranchId,
        first: ItemId,
        pending: ItemId,
        hidden_item: ItemId,
        bot: SessionId,
    }

    impl Fixture {
        fn persist(&self, directory: &std::path::Path) -> std::path::PathBuf {
            let path = directory.join("ash.sqlite3");
            std::fs::write(directory.join("ash.lock"), []).unwrap();
            let mut db = Connection::open(&path).unwrap();
            crate::database::copy(&self.source, &mut db).unwrap();
            path
        }

        fn new(valid_receipt: bool) -> Self {
            let mut source = Connection::open_in_memory().unwrap();
            let tx = source.transaction().unwrap();
            crate::initialize_schema(&tx).unwrap();
            let session = SessionId::new();
            let project = ProjectId::new();
            let selected = BranchId::new();
            let hidden = BranchId::new();
            let first = ItemId::new();
            let pending = ItemId::new();
            let hidden_item = ItemId::new();
            let session_key = session.to_string();
            let project_key = project.to_string();
            tx.execute(
                "INSERT INTO projects(id,directory) VALUES(?1,'/fixture')",
                [&project_key],
            )
            .unwrap();
            tx.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at)
                VALUES(?1,?2,?1,?3,'fixture','{\"model\":\"fixture/model\"}',?4,?4)", params![session_key,project_key,selected.to_string(),AT]).unwrap();
            tx.execute(
                "INSERT INTO session_workspaces VALUES(?1,?2)",
                params![session_key, project_key],
            )
            .unwrap();
            for branch in [selected, hidden] {
                tx.execute(
                    "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'null',7)",
                    params![branch.to_string(), session_key],
                )
                .unwrap();
            }
            for (id, branch, order, mode, withdrawn) in [
                (first, selected, 1, InputMode::Followup, true),
                (pending, selected, 5, InputMode::Followup, false),
                (hidden_item, hidden, 6, InputMode::Steer, false),
            ] {
                let turn = TurnId::new().to_string();
                let state = if withdrawn {
                    TurnState::Withdrawn {
                        first_item: id,
                        at: AT.into(),
                    }
                } else {
                    TurnState::Pending { first_item: id }
                };
                tx.execute("INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,?4,?5)", params![turn,session_key,branch.to_string(),AT,serde_json::to_string(&state).unwrap()]).unwrap();
                let mut content = vec![MessageContent::Text {
                    text: "fixture input".into(),
                }];
                if id == first {
                    content.push(MessageContent::Image {
                        media_type: "image/png".into(),
                        data: Default::default(),
                        alt: None,
                    });
                }
                let body = ItemBody::Message {
                    source: MessageSource::User,
                    content,
                    submission: Some(Submission {
                        original_branch_id: branch,
                        original_mode: mode,
                        queue_order: QueueOrder(order),
                        created_at: AT.into(),
                    }),
                    reply_to: None,
                };
                tx.execute(
                    "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,0,?4)",
                    params![
                        id.to_string(),
                        session_key,
                        turn,
                        serde_json::to_string(&body).unwrap()
                    ],
                )
                .unwrap();
            }
            tx.execute(
                "INSERT INTO item_images VALUES(?1,1,?2)",
                params![first.to_string(), BYTES],
            )
            .unwrap();
            const JSON: &[u8] = br#"{"content":[{"Text":"fixture input"},{"Image":{"media_type":"image/png","data":[0,127,128,255]}}]}"#;
            let receipt = if valid_receipt {
                format!("{:x}", Sha256::digest(JSON))
            } else {
                "0".repeat(64)
            };
            tx.execute(
                "INSERT INTO session_starts VALUES(?1,?2,'fixture/model',?3,?4,?5)",
                params![
                    session_key,
                    project_key,
                    selected.to_string(),
                    first.to_string(),
                    receipt
                ],
            )
            .unwrap();
            let bot = SessionId::new();
            let bot_project = ProjectId::new();
            let bot_branch = BranchId::new();
            let bot_key = bot.to_string();
            tx.execute(
                "INSERT INTO projects(id,directory) VALUES(?1,'/fixture-bot')",
                [bot_project.to_string()],
            )
            .unwrap();
            let config = serde_json::to_string(&ash_agent::AgentConfig::new(
                ash_core::ModelId::new(ROUTE),
                None,
                None,
            ))
            .unwrap();
            tx.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at)
                VALUES(?1,?2,?1,?3,'Bot',?4,?5,?5)", params![bot_key,bot_project.to_string(),bot_branch.to_string(),config,AT]).unwrap();
            tx.execute(
                "INSERT INTO session_workspaces VALUES(?1,?2)",
                params![bot_key, bot_project.to_string()],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'null',1)",
                params![bot_branch.to_string(), bot_key],
            )
            .unwrap();
            let creation = json!({"id":bot,"config":{"name":"Bot","enabled":false,"model":null,"profile":{
                "description":"","instructions":"","tools":[],"skills":[],"mcp_servers":[]},"allowed_projects":[]}}).to_string();
            tx.execute(
                "INSERT INTO bots(session_id,enabled,creation_spec) VALUES(?1,0,?2)",
                params![bot_key, creation],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO bot_workspaces VALUES(?1,?2)",
                params![bot_project.to_string(), bot_key],
            )
            .unwrap();
            tx.execute("INSERT INTO bot_schedules(id,bot_id,config,next_at,revision) VALUES(?1,?2,?3,1000,2)", params![SCHEDULE.to_string(),bot_key,
                json!({"name":"fixture","enabled":false,"interval_seconds":60,"action":{"kind":"script","script":"exit 99","timeout_seconds":1}}).to_string()]).unwrap();
            tx.execute("INSERT INTO bot_schedule_runs VALUES(?1,100,101,102,?2,'saved output','saved stderr')", params![SCHEDULE.to_string(),
                json!({"status":"succeeded","notification":"none","delivered":null,"branch_id":null,"exit_code":0,"signal":null,"duration_ms":1,"error":null}).to_string()]).unwrap();
            tx.commit().unwrap();
            Self {
                source,
                session,
                project,
                selected,
                hidden,
                first,
                pending,
                hidden_item,
                bot,
            }
        }

        fn finished_history(
            &mut self,
            budget: Option<ash_core::BudgetCheckpoint>,
            with_tool: bool,
        ) -> ([ItemId; 3], Option<[ItemId; 6]>) {
            self.finished_history_with_inbox(budget, with_tool, None)
        }

        fn finished_history_with_inbox(
            &mut self,
            budget: Option<ash_core::BudgetCheckpoint>,
            with_tool: bool,
            inbox: Option<(ItemId, ItemBody)>,
        ) -> ([ItemId; 3], Option<[ItemId; 6]>) {
            use ash_core::{StopReason, TurnCursor, TurnHead, TurnKind, TurnResult, Usage};
            let tx = self.source.transaction().unwrap();
            let turn = TurnId::new();
            let ids = [ItemId::new(), ItemId::new(), ItemId::new()];
            let steer = inbox.as_ref().map_or_else(ItemId::new, |(item, _)| *item);
            let state = TurnState::Finished {
                execution: TurnKind::Conversation,
                parent: None,
                started_at: AT.into(),
                finished_at: AT.into(),
                result: TurnResult::Stopped(StopReason::EndTurn),
                usage: Usage {
                    input_tokens: 17,
                    output_tokens: 8,
                    generation_ms: 42,
                },
                consumed_through: Some(if with_tool { steer } else { ids[0] }),
            };
            tx.execute("INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,?4,?5)",
                params![turn.to_string(),self.session.to_string(),self.selected.to_string(),AT,serde_json::to_string(&state).unwrap()]).unwrap();
            let input = ItemBody::Message {
                source: MessageSource::User,
                content: vec![
                    MessageContent::Text {
                        text: "historical input".into(),
                    },
                    MessageContent::Image {
                        media_type: "image/png".into(),
                        data: Default::default(),
                        alt: None,
                    },
                ],
                submission: Some(Submission {
                    original_branch_id: self.selected,
                    original_mode: InputMode::Followup,
                    queue_order: QueueOrder(3),
                    created_at: AT.into(),
                }),
                reply_to: None,
            };
            let answer = ItemBody::Message {
                source: MessageSource::Assistant,
                content: vec![MessageContent::Text {
                    text: "historical answer".into(),
                }],
                submission: None,
                reply_to: None,
            };
            let mut rows = vec![(ids[0], input)];
            let process = with_tool.then(|| {
                let thought = ItemId::new();
                let tool = ItemId::new();
                let [baseline, response_context, inbox_context] =
                    std::array::from_fn(|_| ItemId::new());
                let values = vec![context_record("original instructions")];
                rows.extend([
                    (
                        baseline,
                        ItemBody::ContextBaseline {
                            system: ash_core::render_system(&values),
                            values,
                        },
                    ),
                    (
                        thought,
                        ItemBody::Reasoning {
                            text: "historical thinking".into(),
                            elapsed_seconds: 3,
                        },
                    ),
                    (
                        tool,
                        ItemBody::Tool {
                            call_id: ash_core::ToolCallId::from_provider("fixture-call"),
                            name: "calculator".into(),
                            preview: Default::default(),
                            progress: ash_core::ToolProgress::Finished {
                                input: json!({"x":2}),
                                result: Ok(ash_core::ToolOutput::with_attachments(
                                    "4",
                                    vec![
                                        Content::Text("slot zero".into()),
                                        Content::Image {
                                            media_type: "image/png".into(),
                                            data: Default::default(),
                                        },
                                    ],
                                )),
                            },
                        },
                    ),
                    (ItemId::new(), ItemBody::ResponseEnd { budget: None }),
                    (
                        response_context,
                        ItemBody::Context {
                            update: context_record("after response"),
                        },
                    ),
                ]);
                rows.push(inbox.unwrap_or((
                    steer,
                    ItemBody::Message {
                        source: MessageSource::User,
                        content: vec![MessageContent::Text {
                            text: "historical steer".into(),
                        }],
                        submission: Some(Submission {
                            original_branch_id: self.selected,
                            original_mode: InputMode::Steer,
                            queue_order: QueueOrder(4),
                            created_at: AT.into(),
                        }),
                        reply_to: None,
                    },
                )));
                rows.push((
                    inbox_context,
                    ItemBody::Context {
                        update: context_record("after inbox"),
                    },
                ));
                [
                    thought,
                    tool,
                    steer,
                    baseline,
                    response_context,
                    inbox_context,
                ]
            });
            rows.extend([(ids[1], answer), (ids[2], ItemBody::ResponseEnd { budget })]);
            for (position, (id, mut body)) in rows.into_iter().enumerate() {
                let images: Vec<_> = super::super::turn_storage::images(&mut body)
                    .filter(|(_, data)| !data.is_empty())
                    .map(|(index, data)| (index, std::mem::take(data)))
                    .collect();
                tx.execute(
                    "INSERT INTO items(id,session_id,turn_id,position,body,provider) VALUES(?1,?2,?3,?4,?5,?6)",
                    params![
                        id.to_string(),
                        self.session.to_string(),
                        turn.to_string(),
                        position as i64,
                        serde_json::to_string(&body).unwrap(),
                        (with_tool && id==ids[1]).then_some(IMPORTED_PROVIDER)
                    ],
                )
                .unwrap();
                for (index, data) in images {
                    tx.execute(
                        "INSERT INTO item_images VALUES(?1,?2,?3)",
                        params![id.to_string(), index as i64, data.as_ref()],
                    )
                    .unwrap();
                }
            }
            tx.execute(
                "INSERT INTO item_images VALUES(?1,1,?2)",
                params![ids[0].to_string(), BYTES],
            )
            .unwrap();
            if let Some([_, tool, ..]) = process {
                tx.execute(
                    "INSERT INTO item_images VALUES(?1,1,?2)",
                    params![tool.to_string(), BYTES],
                )
                .unwrap();
            }
            let head = TurnHead::Fixed {
                cursor: TurnCursor::EndOfTurn { turn_id: turn },
            };
            tx.execute(
                "UPDATE branches SET head=?2 WHERE id=?1",
                params![
                    self.selected.to_string(),
                    serde_json::to_string(&head).unwrap()
                ],
            )
            .unwrap();
            let fork = TurnCursor::ThroughItem {
                turn_id: turn,
                item_id: ids[1],
            };
            let head = TurnHead::Fixed { cursor: fork };
            tx.execute(
                "UPDATE branches SET head=?2,fork=?3 WHERE id=?1",
                params![
                    self.hidden.to_string(),
                    serde_json::to_string(&head).unwrap(),
                    serde_json::to_string(&fork).unwrap()
                ],
            )
            .unwrap();
            tx.commit().unwrap();
            (ids, process)
        }

        fn running_history(
            &mut self,
            consumed: bool,
            sealed: bool,
        ) -> (TurnId, ItemId, Option<ItemId>) {
            use ash_core::{ProviderBoundary, TurnHead, TurnKind, Usage};
            let tx = self.source.transaction().unwrap();
            let turn = TurnId::new();
            let input = ItemId::new();
            let answer = consumed.then(ItemId::new);
            let state = TurnState::Running {
                execution: TurnKind::Conversation,
                parent: None,
                started_at: AT.into(),
                usage: Usage {
                    input_tokens: u64::from(consumed) * 17,
                    output_tokens: u64::from(consumed) * 8,
                    generation_ms: 42,
                },
                consumed_through: consumed.then_some(input),
            };
            tx.execute("INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,?4,?5)",params![turn.to_string(),self.session.to_string(),self.selected.to_string(),AT,serde_json::to_string(&state).unwrap()]).unwrap();
            let mut rows = vec![(
                input,
                ItemBody::Message {
                    source: MessageSource::User,
                    content: vec![MessageContent::Text {
                        text: "claimed input".into(),
                    }],
                    submission: Some(Submission {
                        original_branch_id: self.selected,
                        original_mode: InputMode::Followup,
                        queue_order: QueueOrder(3),
                        created_at: AT.into(),
                    }),
                    reply_to: None,
                },
            )];
            if let Some(answer) = answer {
                rows.push((
                    answer,
                    ItemBody::Message {
                        source: MessageSource::Assistant,
                        content: vec![MessageContent::Text {
                            text: "confirmed response".into(),
                        }],
                        submission: None,
                        reply_to: None,
                    },
                ));
                if sealed {
                    rows.push((ItemId::new(), ItemBody::ResponseEnd { budget: None }));
                }
            }
            for (at, (id, body)) in rows.into_iter().enumerate() {
                tx.execute(
                    "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,?4,?5)",
                    params![
                        id.to_string(),
                        self.session.to_string(),
                        turn.to_string(),
                        at as i64,
                        serde_json::to_string(&body).unwrap()
                    ],
                )
                .unwrap();
            }
            tx.execute(
                "UPDATE branches SET head=?2,provider_floor=?3 WHERE id=?1",
                params![
                    self.selected.to_string(),
                    serde_json::to_string(&TurnHead::Running { turn_id: turn }).unwrap(),
                    serde_json::to_string(&ProviderBoundary::ThroughTurn { turn_id: turn })
                        .unwrap()
                ],
            )
            .unwrap();
            tx.execute(
                "UPDATE sessions SET dispatch_state='queued' WHERE id=?1",
                [self.session.to_string()],
            )
            .unwrap();
            tx.commit().unwrap();
            (turn, input, answer)
        }

        fn append_summary(
            &mut self,
            wrong_cut: bool,
            result: ash_core::TurnResult,
        ) -> (ItemId, Option<ItemId>) {
            use ash_core::{ItemSummary, TurnCursor, TurnHead, TurnKind, TurnResult, Usage};
            let tx = self.source.transaction().unwrap();
            let raw: String = tx
                .query_row(
                    "SELECT head FROM branches WHERE id=?1",
                    [self.selected.to_string()],
                    |row| row.get(0),
                )
                .unwrap();
            let TurnHead::Fixed { cursor: parent } = serde_json::from_str(&raw).unwrap() else {
                panic!("expected finished history fixture")
            };
            let covered = if wrong_cut {
                let TurnCursor::EndOfTurn { turn_id } = parent else {
                    panic!("expected end")
                };
                let raw: String = tx
                    .query_row(
                        "SELECT id FROM items WHERE turn_id=?1 AND position=0",
                        [turn_id.to_string()],
                        |row| row.get(0),
                    )
                    .unwrap();
                TurnCursor::ThroughItem {
                    turn_id,
                    item_id: raw.parse().unwrap(),
                }
            } else {
                parent
            };
            let turn = TurnId::new();
            let state = TurnState::Finished {
                execution: TurnKind::Compaction,
                parent: Some(parent),
                started_at: AT.into(),
                finished_at: AT.into(),
                result: result.clone(),
                consumed_through: None,
                usage: Usage {
                    input_tokens: 3,
                    output_tokens: 2,
                    generation_ms: 5,
                },
            };
            tx.execute("INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,?4,?5)", params![turn.to_string(),self.session.to_string(),self.selected.to_string(),AT,serde_json::to_string(&state).unwrap()]).unwrap();
            let id = ItemId::new();
            let baseline = ItemId::new();
            let progress = match result {
                TurnResult::Failed(error) => ItemSummary::Failed {
                    error,
                    elapsed_seconds: 7,
                },
                TurnResult::Cancelled => ItemSummary::Cancelled { elapsed_seconds: 7 },
                _ => ItemSummary::Finished {
                    text: "distilled history".into(),
                    covered,
                    elapsed_seconds: 7,
                },
            };
            let baseline = matches!(progress, ItemSummary::Finished { .. }).then_some(baseline);
            let mut rows = vec![(id, ItemBody::Summary { progress })];
            if let Some(baseline) = baseline {
                let values = vec![context_record("frozen after compaction")];
                rows.push((
                    baseline,
                    ItemBody::ContextBaseline {
                        system: ash_core::render_system(&values),
                        values,
                    },
                ));
            }
            for (at, (id, body)) in rows.into_iter().enumerate() {
                tx.execute(
                    "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,?4,?5)",
                    params![
                        id.to_string(),
                        self.session.to_string(),
                        turn.to_string(),
                        at as i64,
                        serde_json::to_string(&body).unwrap()
                    ],
                )
                .unwrap();
            }
            let head = TurnHead::Fixed {
                cursor: TurnCursor::EndOfTurn { turn_id: turn },
            };
            tx.execute(
                "UPDATE branches SET head=?2 WHERE id=?1",
                params![
                    self.selected.to_string(),
                    serde_json::to_string(&head).unwrap()
                ],
            )
            .unwrap();
            tx.commit().unwrap();
            (id, baseline)
        }

        fn stage_foundation_and_schedule(
            source: &Connection,
            target: &Transaction<'_>,
            plan: &Plan,
        ) {
            let report = flat_foundation_import::import(source, target, plan).unwrap();
            let bots = report.retained_bots.into_iter().collect();
            let schedules = flat_schedule_import::import(source, target, &bots).unwrap();
            assert_eq!((schedules.schedules, schedules.runs), (1, 1));
        }
    }

    fn context_record(text: &str) -> ash_core::ContextRecord {
        ash_core::ContextRecord::new(ash_core::ContextUpdate::Section {
            source: "skills".into(),
            key: "guidance".into(),
            text: Some(text.into()),
        })
    }

    struct Capture(tokio::sync::mpsc::UnboundedSender<ash_core::ModelContext>);
    impl ash_core::ModelClient for Capture {
        fn stream(
            &self,
            request: ash_core::ModelRequest,
        ) -> std::result::Result<ash_core::ModelStream, ash_core::ProtocolError> {
            self.0.send(request.context).unwrap();
            Ok(Box::pin(futures::stream::iter([
                Ok(ash_core::ModelEvent::Text("new answer".into())),
                Ok(ash_core::ModelEvent::Stop(ash_core::StopReason::EndTurn)),
            ])))
        }
    }

    #[tokio::test]
    async fn confirmed_history_reopens_and_projects_original_model_input_and_response() {
        use ash_app::session::{HistoryCut, HistoryDirection, HistoryRead};
        use ash_core::ModelItem;
        let mut f = Fixture::new(true);
        let budget = checkpoint();
        let ([input, answer, end], process) = f.finished_history(Some(budget.clone()), true);
        let [thought, tool, steer, baseline, response_context, inbox_context] = process.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        f.source
            .execute(
                "UPDATE projects SET directory=?1 WHERE id=?2",
                params![workspace.to_str().unwrap(), f.project.to_string()],
            )
            .unwrap();
        let path = dir.path().join("ash.sqlite3");
        let source_dir = tempfile::tempdir().unwrap();
        let source_path = f.persist(source_dir.path());
        let before = std::fs::read(&source_path).unwrap();
        let backup = dir.path().join("backup.sqlite3");
        let report = crate::prepare_flat_candidate(
            source_dir.path(),
            Some(crate::CandidateOutput {
                candidate: &path,
                backup: &backup,
            }),
        )
        .unwrap();
        assert_eq!(std::fs::read(&source_path).unwrap(), before);
        let facts = serde_json::to_value(report).unwrap();
        assert_eq!(facts["foundation"]["sessions"], 2);
        assert_eq!(facts["schedules"]["runs"], 1);
        assert_eq!(facts["unpositioned"], 3);
        assert_eq!(facts["start_receipts"], 1);
        let db = Connection::open(&path).unwrap();
        let (head, public): (i64, i64) = db
            .query_row(
                "SELECT head_position,history_head FROM branches WHERE id=?1",
                [f.selected.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((head, public), (13, 11));
        let (head, public): (i64, i64) = db
            .query_row(
                "SELECT head_position,history_head FROM branches WHERE id=?1",
                [f.hidden.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((head, public), (11, 11));
        let (received,consumed,queued): (i64,i64,bool) = db.query_row(
            "SELECT (SELECT position FROM branch_marks WHERE kind='inputs_received'),json_extract(body,'$.consumed'),EXISTS(SELECT 1 FROM queue WHERE item_id=?2) FROM items WHERE id=?1",params![end.to_string(),steer.to_string()], |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).unwrap();
        assert_eq!((received, consumed, queued), (9, 8, false));
        let private: String = db
            .query_row(
                "SELECT visibility FROM items WHERE id=?1",
                [end.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(private, "private");
        let baseline_privacy: (String, Option<String>) = db
            .query_row(
                "SELECT visibility,preview FROM items WHERE id=?1",
                [baseline.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(baseline_privacy, ("private".into(), None));
        let (archived, live): (String, Option<String>) = db
            .query_row(
                "SELECT imported_provider,provider FROM items WHERE id=?1",
                [answer.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(archived, IMPORTED_PROVIDER);
        assert_eq!(live, None);
        let calibration: String = db
            .query_row(
                "SELECT response_budget FROM items WHERE id=?1",
                [end.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<ash_core::BudgetCheckpoint>(&calibration).unwrap(),
            budget
        );
        drop(db);
        let (send, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let models = ash_app::Models::from_config(serde_json::from_value(json!({
            "providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":32768}}}}
        })).unwrap()).unwrap().with_client(ROUTE, Arc::new(Capture(send))).unwrap();
        let app = ash_app::App::open(
            ash_app::AppConfig {
                data_dir: dir.path().to_owned(),
                ..Default::default()
            },
            Arc::new(models),
        )
        .await
        .unwrap();
        let flat = &app;
        let scope = ash_app::session_publication::BranchScope {
            session_id: f.session,
            branch_id: f.selected,
        };
        let opening = flat.watch_session(scope).await.unwrap();
        assert_eq!(opening.snapshot().baseline.history_head.unwrap().get(), 11);
        let page = flat
            .history(
                scope,
                HistoryRead {
                    cut: HistoryCut::Head,
                    direction: HistoryDirection::Recent,
                    limit: 8,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            page.items.iter().map(|item| item.id()).collect::<Vec<_>>(),
            [
                input,
                thought,
                tool,
                response_context,
                steer,
                inbox_context,
                answer
            ]
        );
        assert_eq!(
            app.item_image(f.session, input, 1)
                .await
                .unwrap()
                .data
                .as_ref(),
            BYTES
        );
        assert_eq!(
            app.item_image(f.session, tool, 1)
                .await
                .unwrap()
                .data
                .as_ref(),
            BYTES
        );
        assert!(requests.try_recv().is_err());
        app.resume(f.session).await.unwrap();
        let context = tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(context.budget_checkpoint(), Some(&budget));
        assert_eq!(
            context.baseline(),
            Some([context_record("original instructions")].as_slice())
        );
        let [(recorded, items)] = context.history() else {
            panic!("missing historical exchange")
        };
        assert_eq!(
            recorded.content,
            [
                Content::Text("historical input".into()),
                Content::Image {
                    media_type: "image/png".into(),
                    data: Arc::from(BYTES)
                }
            ]
        );
        let [thought, tool, end, response_context, supplement, inbox_context, answer, last] =
            items.as_slice()
        else {
            panic!("unexpected model atom order")
        };
        assert!(
            matches!(thought.as_ref(),ModelItem::Thought {text,elapsed_seconds:3} if text=="historical thinking")
        );
        let ModelItem::ToolCall(call) = tool.as_ref() else {
            panic!("missing historical tool call")
        };
        assert_eq!(call.id.as_str(), "fixture-call");
        assert_eq!(call.arguments, json!({"x":2}));
        let output = call.result.as_ref().unwrap();
        assert_eq!(output.text, "4");
        assert_eq!(
            output.attachments,
            [
                Content::Text("slot zero".into()),
                Content::Image {
                    media_type: "image/png".into(),
                    data: Arc::from(BYTES)
                }
            ]
        );
        assert!(matches!(end.as_ref(), ModelItem::ResponseEnd));
        assert!(
            matches!(response_context.as_ref(),ModelItem::Context(record) if record==&context_record("after response"))
        );
        assert!(
            matches!(inbox_context.as_ref(),ModelItem::Context(record) if record==&context_record("after inbox"))
        );
        assert!(
            matches!(supplement.as_ref(), ModelItem::Input(input) if input.text()=="historical steer")
        );
        assert!(matches!(answer.as_ref(),ModelItem::Text(text) if text=="historical answer"));
        assert!(matches!(last.as_ref(), ModelItem::ResponseEnd));
        assert_eq!(context.current().unwrap().0.text(), "fixture input");
        app.drain(f.session).await.unwrap();
        app.shutdown().await.unwrap();
        let db = Connection::open(&path).unwrap();
        let usage: String = db
            .query_row(
                "SELECT usage FROM sessions WHERE id=?1",
                [f.session.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        let usage: ash_core::Usage = serde_json::from_str(&usage).unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (17, 8));
        assert!(usage.generation_ms >= 42);
    }

    #[test]
    fn unsealed_running_response_rolls_back_without_inventing_its_end() {
        let mut f = Fixture::new(true);
        let (turn, _, _) = f.running_history(true, false);
        let mut db = Connection::open_in_memory().unwrap();
        assert!(
            matches!(crate::flat_candidate_import::build(&f.source,&mut db),
            Err(crate::flat_candidate_import::Error::History(crate::flat_history_import::Error::Execution(id))) if id==turn)
        );
        assert_eq!(schema_objects(&db), 0);
    }

    #[test]
    fn detached_running_branch_does_not_receive_an_interruption() {
        let mut f = Fixture::new(true);
        f.running_history(false, true);
        f.source
            .execute(
                "UPDATE sessions SET selected_branch_id=?2 WHERE id=?1",
                params![f.session.to_string(), f.hidden.to_string()],
            )
            .unwrap();
        let mut db = Connection::open_in_memory().unwrap();
        assert!(
            matches!(crate::flat_candidate_import::build(&f.source,&mut db),
            Err(crate::flat_candidate_import::Error::Plan(crate::flat_session_plan::Error::Head(id))) if id==f.selected)
        );
        assert_eq!(schema_objects(&db), 0);
    }

    #[tokio::test]
    async fn interrupted_roots_reopen_without_replaying_claims_or_granting_dispatch() {
        use ash_app::session::{HistoryCut, HistoryDirection, HistoryItem, HistoryRead};
        use ash_app::session_publication::{BranchScope, ErrorInfo, ExecutionResult};
        for consumed in [false, true] {
            let mut f = Fixture::new(true);
            let (turn, input, answer) = f.running_history(consumed, true);
            let dir = tempfile::tempdir().unwrap();
            let mut db = Connection::open(dir.path().join(FLAT_PREVIEW_DATABASE)).unwrap();
            crate::flat_candidate_import::build(&f.source, &mut db).unwrap();
            let (accepted,closed,elapsed,floor,head): (i64,i64,Option<i64>,i64,i64)=db.query_row(
                "SELECT (SELECT count(*) FROM branch_marks WHERE execution_id=?1 AND kind='input_accepted'),(SELECT count(*) FROM branch_marks WHERE execution_id=?1 AND result='interrupted'),(SELECT elapsed_ms FROM branch_marks WHERE execution_id=?1 AND result='interrupted'),provider_floor,head_position FROM branches WHERE id=?2",params![turn.to_string(),f.selected.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).unwrap();
            assert_eq!(
                (accepted, closed, elapsed, floor, head),
                (
                    i64::from(consumed),
                    1,
                    None,
                    if consumed { 4 } else { 1 },
                    if consumed { 6 } else { 3 }
                )
            );
            assert_eq!(
                f.source
                    .query_row(
                        "SELECT state_kind FROM turns WHERE id=?1",
                        [turn.to_string()],
                        |r| r.get::<_, String>(0)
                    )
                    .unwrap(),
                "running"
            );
            drop(db);
            let (send, mut requests) = tokio::sync::mpsc::unbounded_channel();
            let app = ash_app::App::start_flat_preview(
                dir.path().to_owned(),
                ROUTE.into(),
                Arc::new(Capture(send)),
                32_768,
                Arc::default(),
                true,
            )
            .await
            .unwrap();
            let flat = &app;
            let scope = BranchScope {
                session_id: f.session,
                branch_id: f.selected,
            };
            let opening = flat.watch_session(scope).await.unwrap();
            let state = &opening.snapshot().baseline;
            assert!(state.execution_id.is_none() && state.queue.paused && state.tail_closed);
            assert_eq!(
                state.last_result,
                Some(ExecutionResult::Failed(ErrorInfo::Interrupted))
            );
            assert_eq!(
                state.queue.entries.iter().map(|e| e.id).collect::<Vec<_>>(),
                [f.pending]
            );
            let history = flat
                .history(
                    scope,
                    HistoryRead {
                        cut: HistoryCut::Head,
                        direction: HistoryDirection::Recent,
                        limit: 8,
                    },
                )
                .await
                .unwrap();
            let (last, original) = history.items.split_last().unwrap();
            assert!(
                matches!(last,HistoryItem::Error(error) if error.error==ErrorInfo::Interrupted)
            );
            assert_eq!(
                original.iter().map(HistoryItem::id).collect::<Vec<_>>(),
                std::iter::once(input).chain(answer).collect::<Vec<_>>()
            );
            assert!(requests.try_recv().is_err());
            app.resume(f.session).await.unwrap();
            let context = tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(context.current().unwrap().0.text(), "fixture input");
            if consumed {
                let [(input, output)] = context.history() else {
                    panic!("expected one recovered history exchange")
                };
                assert_eq!(input.text(), "claimed input");
                assert!(
                    matches!(output.as_slice(),[answer,end] if matches!(answer.as_ref(),ash_core::ModelItem::Text(text) if text=="confirmed response") && matches!(end.as_ref(),ash_core::ModelItem::ResponseEnd))
                );
            } else {
                assert!(context.history().is_empty());
            }
            app.drain(f.session).await.unwrap();
            app.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn summary_reopens_as_exact_checkpoint_with_original_private_baseline() {
        use ash_app::session::{
            HistoryCut, HistoryDirection, HistoryItem, HistoryRead, ItemDetail, SummaryDetail,
        };
        let mut f = Fixture::new(true);
        let ([input, answer, _], _) = f.finished_history(None, false);
        let (summary, baseline) = f.append_summary(
            false,
            ash_core::TurnResult::Stopped(ash_core::StopReason::EndTurn),
        );
        let baseline = baseline.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut db = Connection::open(dir.path().join(FLAT_PREVIEW_DATABASE)).unwrap();
        crate::flat_candidate_import::build(&f.source, &mut db).unwrap();
        let private: String = db
            .query_row(
                "SELECT kind FROM items WHERE id=?1 AND visibility='private'",
                [baseline.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(private, "summary_baseline");
        let duration: i64 = db
            .query_row(
                "SELECT summary_elapsed_seconds FROM items WHERE id=?1",
                [summary.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(duration, 7);
        let usage: String = db
            .query_row(
                "SELECT usage FROM sessions WHERE id=?1",
                [f.session.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<ash_core::Usage>(&usage).unwrap(),
            ash_core::Usage {
                input_tokens: 20,
                output_tokens: 10,
                generation_ms: 47
            }
        );
        drop(db);
        let (send, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let app = ash_app::App::start_flat_preview(
            dir.path().to_owned(),
            ROUTE.into(),
            Arc::new(Capture(send)),
            32_768,
            Arc::default(),
            true,
        )
        .await
        .unwrap();
        let scope = ash_app::session_publication::BranchScope {
            session_id: f.session,
            branch_id: f.selected,
        };
        let flat = &app;
        let page = flat
            .history(
                scope,
                HistoryRead {
                    cut: HistoryCut::Head,
                    direction: HistoryDirection::Recent,
                    limit: 8,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            page.items.iter().map(HistoryItem::id).collect::<Vec<_>>(),
            [input, answer, summary]
        );
        assert!(
            matches!(page.items.last(),Some(HistoryItem::Summary(item)) if item.phase==ash_app::session_publication::SummaryPhase::Finished)
        );
        assert!(
            matches!(flat.item_detail(scope,summary).await.unwrap(),Some(ItemDetail::Summary(SummaryDetail::Finished {text,through,..})) if text=="distilled history" && through.get()==3)
        );
        assert!(matches!(
            flat.item_detail(scope, baseline).await,
            Err(ash_core::AshError::App(ash_core::AppError::NotFound))
        ));
        assert!(requests.try_recv().is_err());
        app.resume(f.session).await.unwrap();
        let context = tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(context.summary(), Some("distilled history"));
        assert!(context.history().is_empty());
        assert_eq!(
            context.baseline(),
            Some([context_record("frozen after compaction")].as_slice())
        );
        app.drain(f.session).await.unwrap();
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn terminal_summaries_preserve_history_without_exposing_failure_text() {
        use ash_app::session::{ItemDetail, SummaryDetail};
        use ash_app::session_publication::{BranchScope, ErrorInfo, ExecutionResult};
        use ash_core::TurnResult;
        const PRIVATE: &str = "synthetic raw provider failure";
        for (result, state, original) in [
            (
                TurnResult::Failed(PRIVATE.into()),
                ExecutionResult::Failed(ErrorInfo::ExecutionFailed),
                Some(PRIVATE),
            ),
            (TurnResult::Cancelled, ExecutionResult::Cancelled, None),
        ] {
            let mut f = Fixture::new(true);
            f.finished_history(None, false);
            let (summary, baseline) = f.append_summary(false, result);
            assert!(baseline.is_none());
            let dir = tempfile::tempdir().unwrap();
            let mut db = Connection::open(dir.path().join(FLAT_PREVIEW_DATABASE)).unwrap();
            crate::flat_candidate_import::build(&f.source, &mut db).unwrap();
            let (saved, body): (Option<String>, String) = db
                .query_row(
                    "SELECT imported_summary_failure,body FROM items WHERE id=?1",
                    [summary.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(saved.as_deref(), original);
            assert!(!body.contains(PRIVATE));
            drop(db);
            let (send, mut requests) = tokio::sync::mpsc::unbounded_channel();
            let app = ash_app::App::start_flat_preview(
                dir.path().to_owned(),
                ROUTE.into(),
                Arc::new(Capture(send)),
                32_768,
                Arc::default(),
                true,
            )
            .await
            .unwrap();
            let flat = &app;
            let scope = BranchScope {
                session_id: f.session,
                branch_id: f.selected,
            };
            assert_eq!(
                flat.watch_session(scope)
                    .await
                    .unwrap()
                    .snapshot()
                    .baseline
                    .last_result,
                Some(state)
            );
            let detail = flat.item_detail(scope, summary).await.unwrap();
            if original.is_some() {
                assert!(matches!(
                    detail,
                    Some(ItemDetail::Summary(SummaryDetail::Failed))
                ));
            } else {
                assert!(matches!(
                    detail,
                    Some(ItemDetail::Summary(SummaryDetail::Empty))
                ));
            }
            app.resume(f.session).await.unwrap();
            let context = tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(context.summary().is_none());
            let [(input, output)] = context.history() else {
                panic!("terminal summary erased earlier exchange")
            };
            assert!(matches!(&input.content[0], Content::Text(text) if text=="historical input"));
            assert!(
                matches!(output.as_slice(),[text,end] if matches!(text.as_ref(),ash_core::ModelItem::Text(text) if text=="historical answer") && matches!(end.as_ref(),ash_core::ModelItem::ResponseEnd))
            );
            app.drain(f.session).await.unwrap();
            app.shutdown().await.unwrap();
        }
    }

    #[test]
    fn summary_with_different_coverage_rolls_back_candidate() {
        let mut f = Fixture::new(true);
        f.finished_history(None, false);
        let (summary, _) = f.append_summary(
            true,
            ash_core::TurnResult::Stopped(ash_core::StopReason::EndTurn),
        );
        let mut db = Connection::open_in_memory().unwrap();
        assert!(
            matches!(crate::flat_candidate_import::build(&f.source,&mut db),Err(crate::flat_candidate_import::Error::History(crate::flat_history_import::Error::Summary(id,_))) if id==summary)
        );
        assert_eq!(schema_objects(&db), 0);
    }

    #[test]
    fn oversized_response_checkpoint_rolls_back_history_and_foundation() {
        let mut f = Fixture::new(true);
        let mut budget = checkpoint();
        budget.scope.identity = "x".repeat(1024);
        let ([_, _, end], _) = f.finished_history(Some(budget), false);
        let mut db = Connection::open_in_memory().unwrap();
        assert!(
            matches!(crate::flat_candidate_import::build(&f.source,&mut db),
            Err(crate::flat_candidate_import::Error::History(crate::flat_history_import::Error::Item(id))) if id==end)
        );
        assert_eq!(schema_objects(&db), 0);
        let original: String = f
            .source
            .query_row(
                "SELECT body FROM items WHERE id=?1",
                [end.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(matches!(
            serde_json::from_str::<ItemBody>(&original).unwrap(),
            ItemBody::ResponseEnd { budget: Some(_) }
        ));
    }

    fn schema_objects(db: &Connection) -> i64 {
        db.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn candidate_rejects_a_ledger_delivery_to_another_session() {
        let f = Fixture::new(true);
        f.source.execute("UPDATE bot_schedule_runs SET result=json_set(result,'$.delivered',?1,'$.branch_id',?2)",
            params![f.pending.to_string(),f.selected.to_string()]).unwrap();
        let mut db = Connection::open_in_memory().unwrap();
        assert!(matches!(
            crate::flat_candidate_import::build(&f.source, &mut db),
            Err(crate::flat_candidate_import::Error::ScheduleDelivery)
        ));
        assert_eq!(schema_objects(&db), 0);
    }

    struct HostChild {
        source: ItemId,
        child: SessionId,
        branch: BranchId,
        input: ItemId,
        operation: Uuid,
        request: String,
        receipt: String,
    }

    fn host_child(f: &mut Fixture, present: bool) -> HostChild {
        let ([source_id, ..], _) = f.finished_history(None, false);
        host_child_from(f, present, source_id)
    }

    fn host_child_from(f: &mut Fixture, present: bool, source_id: ItemId) -> HostChild {
        let source = ash_core::ItemRef {
            session_id: f.session,
            item_id: source_id,
            content_index: None,
        };
        let operation = Uuid::new_v4();
        let identity = |kind| {
            Uuid::new_v5(
                &operation,
                format!("ash.host.{kind}/{}", f.session).as_bytes(),
            )
        };
        let child = SessionId::from(identity("child"));
        let input = ItemId::from(identity("input"));
        let branch = BranchId::new();
        let spec = json!({"name":"old worker","input":Input::user("old task"),"profile":null,"request_id":null});
        let mut action = spec.clone();
        action["kind"] = json!("create");
        let request =
            serde_json::to_string_pretty(&json!({"id":operation,"source":source,"action":action}))
                .unwrap();
        let receipt = serde_json::to_string_pretty(
            &json!({"kind":"input","agent_id":child,"input_item_id":input}),
        )
        .unwrap();
        let tx = f.source.transaction().unwrap();
        tx.execute(
            "INSERT INTO host_operations VALUES(?1,?2,?3,?4)",
            params![
                f.session.to_string(),
                operation.to_string(),
                request,
                receipt
            ],
        )
        .unwrap();
        if present {
            tx.execute("INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,config,created_at,updated_at)
                SELECT ?1,project_id,id,id,?2,'old worker',config,?3,?3 FROM sessions WHERE id=?4",
                params![child.to_string(),branch.to_string(),AT,f.session.to_string()]).unwrap();
            tx.execute("INSERT INTO session_workspaces SELECT ?1,project_id FROM session_workspaces WHERE session_id=?2",params![child.to_string(),f.session.to_string()]).unwrap();
            tx.execute(
                "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'null',2)",
                params![branch.to_string(), child.to_string()],
            )
            .unwrap();
            let turn = TurnId::new();
            let state = TurnState::Pending { first_item: input };
            tx.execute("INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,?4,?5)",params![turn.to_string(),child.to_string(),branch.to_string(),AT,serde_json::to_string(&state).unwrap()]).unwrap();
            let body = ItemBody::Message {
                source: MessageSource::Agent {
                    source: Reference::Item {
                        target: source.clone(),
                    },
                },
                content: vec![MessageContent::Text {
                    text: "old task".into(),
                }],
                submission: Some(Submission {
                    original_branch_id: branch,
                    original_mode: InputMode::Followup,
                    queue_order: QueueOrder(1),
                    created_at: AT.into(),
                }),
                reply_to: None,
            };
            tx.execute(
                "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,0,?4)",
                params![
                    input.to_string(),
                    child.to_string(),
                    turn.to_string(),
                    serde_json::to_string(&body).unwrap()
                ],
            )
            .unwrap();
            tx.execute("INSERT INTO agent_creations(session_id,source_session,source,input_id,request) VALUES(?1,?2,?3,?4,?5)",params![child.to_string(),f.session.to_string(),json!({"kind":"host","operation_id":operation,"source":source}).to_string(),input.to_string(),spec.to_string()]).unwrap();
        }
        tx.commit().unwrap();
        HostChild {
            source: source_id,
            child,
            branch,
            input,
            operation,
            request,
            receipt,
        }
    }

    #[derive(Clone, Copy)]
    enum ToolSource {
        Missing,
        Confirmed,
        WrongKind,
        MismatchedReceipt,
    }

    struct ToolChild {
        invocation: ash_core::InvocationRef,
        child: SessionId,
        branch: BranchId,
        input: ItemId,
        raw_source: String,
        raw_request: String,
    }

    fn tool_child(f: &mut Fixture, scenario: ToolSource) -> ToolChild {
        let confirmed = matches!(scenario, ToolSource::Confirmed);
        let ([parent_item, answer, _], tools) = f.finished_history(None, confirmed);
        let turn: String = f
            .source
            .query_row(
                "SELECT turn_id FROM items WHERE id=?1",
                [parent_item.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        let tool_item_id = match scenario {
            ToolSource::Missing | ToolSource::MismatchedReceipt => ItemId::new(),
            ToolSource::Confirmed => tools.unwrap()[1],
            ToolSource::WrongKind => answer,
        };
        let invocation = ash_core::InvocationRef {
            session_id: f.session,
            turn_id: turn.parse().unwrap(),
            tool_item_id,
        };
        let child = SessionId::new();
        let branch = BranchId::new();
        let input = ItemId::new();
        let origin = if confirmed {
            Reference::Item {
                target: ash_core::ItemRef {
                    session_id: f.session,
                    item_id: tool_item_id,
                    content_index: None,
                },
            }
        } else {
            Reference::Invocation {
                target: invocation.clone(),
            }
        };
        let receipt_invocation = if matches!(scenario, ToolSource::MismatchedReceipt) {
            ash_core::InvocationRef {
                tool_item_id: ItemId::new(),
                ..invocation.clone()
            }
        } else {
            invocation.clone()
        };
        let raw_source =
            serde_json::to_string_pretty(&json!({"kind":"tool","invocation":receipt_invocation}))
                .unwrap();
        let raw_request=r#"{ "name": "old worker", "message": "historical task", "reply_mode": "steer", "profile": null }"#.to_owned();
        let tx = f.source.transaction().unwrap();
        tx.execute("INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,config,created_at,updated_at)
            SELECT ?1,project_id,id,id,?2,'old worker',config,?3,?3 FROM sessions WHERE id=?4",
            params![child.to_string(),branch.to_string(),AT,f.session.to_string()]).unwrap();
        tx.execute("INSERT INTO session_workspaces SELECT ?1,project_id FROM session_workspaces WHERE session_id=?2",params![child.to_string(),f.session.to_string()]).unwrap();
        tx.execute(
            "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'null',2)",
            params![branch.to_string(), child.to_string()],
        )
        .unwrap();
        let turn = TurnId::new();
        let state = TurnState::Pending { first_item: input };
        tx.execute(
            "INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,?4,?5)",
            params![
                turn.to_string(),
                child.to_string(),
                branch.to_string(),
                AT,
                serde_json::to_string(&state).unwrap()
            ],
        )
        .unwrap();
        let body = ItemBody::Message {
            source: MessageSource::Agent { source: origin },
            content: vec![MessageContent::Text {
                text: "historical task".into(),
            }],
            submission: Some(Submission {
                original_branch_id: branch,
                original_mode: InputMode::Steer,
                queue_order: QueueOrder(1),
                created_at: AT.into(),
            }),
            reply_to: None,
        };
        tx.execute(
            "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,0,?4)",
            params![
                input.to_string(),
                child.to_string(),
                turn.to_string(),
                serde_json::to_string(&body).unwrap()
            ],
        )
        .unwrap();
        tx.execute("INSERT INTO agent_creations(session_id,source_session,source,input_id,request) VALUES(?1,?2,?3,?4,?5)",params![child.to_string(),f.session.to_string(),raw_source,input.to_string(),raw_request]).unwrap();
        tx.commit().unwrap();
        ToolChild {
            invocation,
            child,
            branch,
            input,
            raw_source,
            raw_request,
        }
    }

    #[tokio::test]
    async fn tool_created_children_reopen_with_original_provenance_and_no_dispatch_grant() {
        use ash_app::session_publication::{AgentReference, BranchScope, ExecutionId, InputSource};
        for scenario in [ToolSource::Missing, ToolSource::Confirmed] {
            let mut f = Fixture::new(true);
            let old = tool_child(&mut f, scenario);
            let dir = tempfile::tempdir().unwrap();
            let mut db = Connection::open(dir.path().join(FLAT_PREVIEW_DATABASE)).unwrap();
            let report = crate::flat_candidate_import::build(&f.source, &mut db).unwrap();
            assert_eq!(
                (
                    report.collaboration.operations,
                    report.collaboration.creations
                ),
                (0, 1)
            );
            let (source,request,real_tool,live_grant):(String,String,bool,bool)=db.query_row(
                "SELECT source,request,EXISTS(SELECT 1 FROM items WHERE id=?2 AND kind='tool'),EXISTS(SELECT 1 FROM flat_agent_creations WHERE child_id=?1)
                 FROM imported_agent_creations WHERE child_id=?1",
                params![old.child.to_string(),old.invocation.tool_item_id.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
            assert_eq!(
                (source, request, real_tool, live_grant),
                (
                    old.raw_source,
                    old.raw_request,
                    matches!(scenario, ToolSource::Confirmed),
                    false
                )
            );
            drop(db);
            let (send, mut requests) = tokio::sync::mpsc::unbounded_channel();
            let app = ash_app::App::start_flat_preview(
                dir.path().to_owned(),
                ROUTE.into(),
                Arc::new(Capture(send)),
                32_768,
                Arc::default(),
                true,
            )
            .await
            .unwrap();
            let flat = &app;
            let scope = BranchScope {
                session_id: old.child,
                branch_id: old.branch,
            };
            let opening = flat.watch_session(scope).await.unwrap();
            let queue = &opening.snapshot().baseline.queue;
            assert!(queue.paused);
            let [entry] = queue.entries.as_slice() else {
                panic!("expected original child task")
            };
            assert_eq!((entry.id, entry.mode), (old.input, InputMode::Steer));
            match entry.source {
                InputSource::Agent {
                    source: AgentReference::Invocation { target },
                } if matches!(scenario, ToolSource::Missing) => {
                    assert_eq!(
                        (target.session_id, target.execution_id, target.tool_item_id),
                        (
                            f.session,
                            ExecutionId(Uuid::from(old.invocation.turn_id)),
                            old.invocation.tool_item_id
                        )
                    );
                }
                InputSource::Agent {
                    source: AgentReference::Item { target },
                } if matches!(scenario, ToolSource::Confirmed) => {
                    assert_eq!(
                        (target.session_id, target.item_id, target.content_index),
                        (f.session, old.invocation.tool_item_id, None)
                    );
                }
                other => panic!("unexpected child provenance: {other:?}"),
            }
            app.resume(f.session).await.unwrap();
            let ctx = tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(ctx.current().unwrap().0.text(), "fixture input");
            assert!(
                flat.watch_session(scope)
                    .await
                    .unwrap()
                    .snapshot()
                    .baseline
                    .queue
                    .paused
            );
            app.drain(f.session).await.unwrap();
            app.shutdown().await.unwrap();
            assert!(requests.try_recv().is_err());
        }
    }

    #[test]
    fn tool_creation_rejects_the_wrong_item_kind_or_rebound_initial_call() {
        use crate::flat_candidate_import::Error as CandidateError;
        use crate::flat_collaboration_import::Error as CollaborationError;
        for scenario in [ToolSource::WrongKind, ToolSource::MismatchedReceipt] {
            let mut f = Fixture::new(true);
            let old = tool_child(&mut f, scenario);
            let mut db = Connection::open_in_memory().unwrap();
            match crate::flat_candidate_import::build(&f.source, &mut db) {
                Err(CandidateError::Collaboration(CollaborationError::Invocation(id)))
                    if matches!(scenario, ToolSource::WrongKind) =>
                {
                    assert_eq!(id, old.input)
                }
                Err(CandidateError::Collaboration(CollaborationError::Creation(id)))
                    if matches!(scenario, ToolSource::MismatchedReceipt) =>
                {
                    assert_eq!(id, old.child)
                }
                other => panic!("unexpected conversion result: {other:?}"),
            }
            assert_eq!(schema_objects(&db), 0);
        }
    }

    fn finished_host_child(f: &mut Fixture, old: &HostChild) -> TurnId {
        claimed_host_child(f, old, false)
    }

    fn claimed_host_child(f: &mut Fixture, old: &HostChild, running: bool) -> TurnId {
        use ash_core::{TurnCursor, TurnHead, Usage};
        let tx = f.source.transaction().unwrap();
        let raw: String = tx
            .query_row(
                "SELECT turn_id FROM items WHERE id=?1",
                [old.input.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        let turn: TurnId = raw.parse().unwrap();
        let state = if running {
            TurnState::Running {
                execution: TurnKind::Conversation,
                parent: None,
                started_at: AT.into(),
                usage: Usage::default(),
                consumed_through: Some(old.input),
            }
        } else {
            TurnState::Finished {
                execution: TurnKind::Conversation,
                parent: None,
                started_at: AT.into(),
                finished_at: AT.into(),
                result: TurnResult::Stopped(StopReason::EndTurn),
                usage: Usage::default(),
                consumed_through: Some(old.input),
            }
        };
        tx.execute(
            "UPDATE turns SET state=?2 WHERE id=?1",
            params![raw, serde_json::to_string(&state).unwrap()],
        )
        .unwrap();
        let answer = ItemBody::Message {
            source: MessageSource::Assistant,
            content: vec![MessageContent::Text {
                text: "original child result".into(),
            }],
            submission: None,
            reply_to: None,
        };
        for (at, body) in [(1, answer), (2, ItemBody::ResponseEnd { budget: None })] {
            tx.execute(
                "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,?4,?5)",
                params![
                    ItemId::new().to_string(),
                    old.child.to_string(),
                    raw,
                    at,
                    serde_json::to_string(&body).unwrap()
                ],
            )
            .unwrap();
        }
        let head = if running {
            TurnHead::Running { turn_id: turn }
        } else {
            TurnHead::Fixed {
                cursor: TurnCursor::EndOfTurn { turn_id: turn },
            }
        };
        tx.execute(
            "UPDATE branches SET head=?2 WHERE id=?1",
            params![
                old.branch.to_string(),
                serde_json::to_string(&head).unwrap()
            ],
        )
        .unwrap();
        tx.commit().unwrap();
        turn
    }

    fn delivered_report(f: &Fixture, child: SessionId, turn: TurnId, result: TurnResult) -> ItemId {
        queue_report(
            f,
            child,
            turn,
            result,
            vec![MessageContent::Text {
                text: "original child result".into(),
            }],
        )
    }

    fn queue_report(
        f: &Fixture,
        child: SessionId,
        turn: TurnId,
        result: TurnResult,
        content: Vec<MessageContent>,
    ) -> ItemId {
        let tx = f.source.unchecked_transaction().unwrap();
        let item = ItemId::from(Uuid::new_v5(
            &Uuid::NAMESPACE_OID,
            format!("ash.agent_finished/{turn}").as_bytes(),
        ));
        let destination = TurnId::new();
        let state = TurnState::Pending { first_item: item };
        tx.execute(
            "UPDATE branches SET next_queue=8 WHERE id=?1",
            [f.selected.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,?4,?5)",
            params![
                destination.to_string(),
                f.session.to_string(),
                f.selected.to_string(),
                AT,
                serde_json::to_string(&state).unwrap()
            ],
        )
        .unwrap();
        let mut body = ItemBody::Message {
            source: MessageSource::AgentFinished {
                execution: ash_core::TurnRef {
                    session_id: child,
                    turn_id: turn,
                },
                result,
            },
            content,
            submission: Some(Submission {
                original_branch_id: f.selected,
                original_mode: InputMode::Inject,
                queue_order: QueueOrder(7),
                created_at: AT.into(),
            }),
            reply_to: None,
        };
        let images: Vec<_> = super::super::turn_storage::images(&mut body)
            .map(|(index, data)| (index, std::mem::take(data)))
            .collect();
        tx.execute(
            "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,0,?4)",
            params![
                item.to_string(),
                f.session.to_string(),
                destination.to_string(),
                serde_json::to_string(&body).unwrap()
            ],
        )
        .unwrap();
        for (index, data) in images {
            tx.execute(
                "INSERT INTO item_images VALUES(?1,?2,?3)",
                params![item.to_string(), index as i64, data.as_ref()],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        item
    }

    #[tokio::test]
    async fn already_delivered_completion_survives_restart_with_or_without_child() {
        use ash_app::session_publication::{
            BranchScope, ExecutionId, ExecutionOutcome, InputSource,
        };
        for present in [true, false] {
            let mut f = Fixture::new(true);
            let old = host_child(&mut f, present);
            let turn = if present {
                finished_host_child(&mut f, &old)
            } else {
                TurnId::new()
            };
            let mut content = vec![MessageContent::Text {
                text: "original child result".into(),
            }];
            if present {
                content.push(MessageContent::Image {
                    media_type: "image/png".into(),
                    data: Arc::from(BYTES),
                    alt: None,
                });
            }
            let item = queue_report(
                &f,
                old.child,
                turn,
                TurnResult::Stopped(StopReason::EndTurn),
                content,
            );
            let dir = tempfile::tempdir().unwrap();
            let mut db = Connection::open(dir.path().join(FLAT_PREVIEW_DATABASE)).unwrap();
            crate::flat_candidate_import::build(&f.source, &mut db).unwrap();
            let archived: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM session_tombstones WHERE session_id=?1)",
                    [old.child.to_string()],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(archived, !present);
            assert_eq!(db.query_row("SELECT count(*) FROM items WHERE CASE WHEN kind='message' THEN json_extract(body,'$.source') END='agent_finished'",[],|r|r.get::<_,i64>(0)).unwrap(),1);
            drop(db);
            let (send, mut requests) = tokio::sync::mpsc::unbounded_channel();
            let app = ash_app::App::start_flat_preview(
                dir.path().to_owned(),
                ROUTE.into(),
                Arc::new(Capture(send)),
                32_768,
                Arc::default(),
                true,
            )
            .await
            .unwrap();
            let flat = &app;
            let parent = BranchScope {
                session_id: f.session,
                branch_id: f.selected,
            };
            let opening = flat.watch_session(parent).await.unwrap();
            let entry = opening
                .snapshot()
                .baseline
                .queue
                .entries
                .iter()
                .find(|e| e.id == item)
                .unwrap();
            assert_eq!(entry.mode, InputMode::Inject);
            let InputSource::AgentFinished { report } = entry.source else {
                panic!("expected completion report")
            };
            assert_eq!(
                (report.session_id, report.execution_id, report.result),
                (
                    old.child,
                    ExecutionId(Uuid::from(turn)),
                    ExecutionOutcome::Done
                )
            );
            assert!(
                matches!(entry.content.first(),Some(ash_app::MessageContentView::Text {text,truncated:false}) if text=="original child result")
            );
            if present {
                assert!(matches!(
                    entry.content.get(1),
                    Some(ash_app::MessageContentView::Image {
                        content_index: 1,
                        ..
                    })
                ));
                assert_eq!(
                    flat.attachment(parent, item, 1)
                        .await
                        .unwrap()
                        .data
                        .as_ref(),
                    BYTES
                );
            } else {
                assert_eq!(entry.content.len(), 1);
            }
            assert!(requests.try_recv().is_err());
            app.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn interrupted_imported_child_reopens_without_parent_delivery() {
        use ash_app::session_publication::{BranchScope, ErrorInfo, ExecutionResult};
        let mut f = Fixture::new(true);
        let old = host_child(&mut f, true);
        let execution = claimed_host_child(&mut f, &old, true);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FLAT_PREVIEW_DATABASE);
        let mut db = Connection::open(&path).unwrap();
        crate::flat_candidate_import::build(&f.source, &mut db).unwrap();
        let source_state: String = f
            .source
            .query_row(
                "SELECT state_kind FROM turns WHERE id=?1",
                [execution.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(source_state, "running");
        drop(db);
        let app = ash_app::App::start_flat_preview(
            dir.path().to_owned(),
            ROUTE.into(),
            Arc::new(NoModel),
            32_768,
            Arc::default(),
            true,
        )
        .await
        .unwrap();
        let flat = &app;
        let scope = BranchScope {
            session_id: old.child,
            branch_id: old.branch,
        };
        let opening = flat.watch_session(scope).await.unwrap();
        let state = &opening.snapshot().baseline;
        assert!(state.execution_id.is_none() && state.tail_closed && state.queue.paused);
        assert_eq!(
            state.last_result,
            Some(ExecutionResult::Failed(ErrorInfo::Interrupted))
        );
        let parent = flat
            .watch_session(BranchScope {
                session_id: f.session,
                branch_id: f.selected,
            })
            .await
            .unwrap();
        assert_eq!(
            parent
                .snapshot()
                .baseline
                .queue
                .entries
                .iter()
                .map(|e| e.id)
                .collect::<Vec<_>>(),
            [f.pending]
        );
        app.shutdown().await.unwrap();
        let db = Connection::open(&path).unwrap();
        let facts:(i64,i64)=db.query_row("SELECT (SELECT count(*) FROM branch_marks WHERE execution_id=?1 AND result='interrupted'),(SELECT count(*) FROM items WHERE CASE WHEN kind='message' THEN json_extract(body,'$.source') END='agent_finished')",[execution.to_string()],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!(facts, (1, 0));
    }

    #[tokio::test]
    async fn consumed_completion_replays_original_attachment_slots_without_requeueing() {
        use ash_app::session::{HistoryCut, HistoryDirection, HistoryItem, HistoryRead};
        use ash_app::session_publication::{BranchScope, MessageSource as PublishedSource};
        let mut f = Fixture::new(true);
        let original = f.first;
        let child = host_child_from(&mut f, true, original);
        let turn = finished_host_child(&mut f, &child);
        let report = ItemId::from(Uuid::new_v5(
            &Uuid::NAMESPACE_OID,
            format!("ash.agent_finished/{turn}").as_bytes(),
        ));
        let bytes: Arc<[u8]> = Arc::from([99, 0, 121]);
        let body = ItemBody::Message {
            source: MessageSource::AgentFinished {
                execution: ash_core::TurnRef {
                    session_id: child.child,
                    turn_id: turn,
                },
                result: TurnResult::Stopped(StopReason::EndTurn),
            },
            content: vec![
                MessageContent::Text {
                    text: "original child result".into(),
                },
                MessageContent::Image {
                    media_type: "image/png".into(),
                    data: bytes.clone(),
                    alt: None,
                },
                MessageContent::Text {
                    text: "additional output".into(),
                },
            ],
            submission: Some(Submission {
                original_branch_id: f.selected,
                original_mode: InputMode::Inject,
                queue_order: QueueOrder(4),
                created_at: AT.into(),
            }),
            reply_to: None,
        };
        f.finished_history_with_inbox(None, true, Some((report, body)));
        let dir = tempfile::tempdir().unwrap();
        let mut db = Connection::open(dir.path().join(FLAT_PREVIEW_DATABASE)).unwrap();
        crate::flat_candidate_import::build(&f.source, &mut db).unwrap();
        drop(db);
        let (send, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let app = ash_app::App::start_flat_preview(
            dir.path().to_owned(),
            ROUTE.into(),
            Arc::new(Capture(send)),
            32_768,
            Arc::default(),
            true,
        )
        .await
        .unwrap();
        let flat = &app;
        let parent = BranchScope {
            session_id: f.session,
            branch_id: f.selected,
        };
        let opening = flat.watch_session(parent).await.unwrap();
        let queue = &opening.snapshot().baseline.queue.entries;
        assert_eq!(
            queue.iter().map(|entry| entry.id).collect::<Vec<_>>(),
            [f.pending]
        );
        let page = flat
            .history(
                parent,
                HistoryRead {
                    cut: HistoryCut::Head,
                    direction: HistoryDirection::Recent,
                    limit: 16,
                },
            )
            .await
            .unwrap();
        assert!(page.items.iter().any(|item| matches!(item,HistoryItem::Message(message) if item.id()==report && matches!(message.source,PublishedSource::AgentFinished{..}))));
        let attachment = flat.attachment(parent, report, 1).await.unwrap();
        assert_eq!(
            (attachment.media_type.as_str(), attachment.data.as_ref()),
            ("image/png", bytes.as_ref())
        );
        assert!(matches!(
            flat.attachment(
                BranchScope {
                    session_id: child.child,
                    branch_id: child.branch
                },
                report,
                1
            )
            .await,
            Err(ash_core::AshError::App(ash_core::AppError::NotFound))
        ));
        assert!(matches!(
            flat.attachment(parent, report, 0).await,
            Err(ash_core::AshError::App(ash_core::AppError::NotFound))
        ));
        app.resume(f.session).await.unwrap();
        let context = tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv())
            .await
            .unwrap()
            .unwrap();
        let [(_, outputs)] = context.history() else {
            panic!("expected original parent exchange")
        };
        let replayed = outputs
            .iter()
            .find_map(|item| match item.as_ref() {
                ash_core::ModelItem::Input(input) => Some(&input.content),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            replayed,
            &[
                Content::Text(format!(
                    "[agent_finished session_id={} execution_id={}]",
                    child.child, turn
                )),
                Content::Text("original child result".into()),
                Content::Image {
                    media_type: "image/png".into(),
                    data: bytes
                },
                Content::Text("additional output".into())
            ]
        );
        app.drain(f.session).await.unwrap();
        app.shutdown().await.unwrap();
    }

    #[test]
    fn positioned_delivery_keeps_origin_that_is_still_pending_or_withdrawn() {
        for withdrawn in [false, true] {
            let mut f = Fixture::new(true);
            let source = if withdrawn { f.first } else { f.pending };
            let old = host_child_from(&mut f, true, source);
            finished_host_child(&mut f, &old);
            let mut db = Connection::open_in_memory().unwrap();
            crate::flat_candidate_import::build(&f.source, &mut db).unwrap();
            let (recorded,has_no_position,withdrawal,queued):(String,bool,Option<String>,bool)=db.query_row(
                "SELECT json_extract(delivery.body,'$.origin.target.item_id'),origin.position IS NULL,origin.withdrawn_at,
                 EXISTS(SELECT 1 FROM queue WHERE item_id=origin.id)
                 FROM items delivery JOIN items origin ON origin.id=?2 WHERE delivery.id=?1 AND delivery.position IS NOT NULL",
                params![old.input.to_string(),source.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
            assert_eq!(
                (recorded, has_no_position, withdrawal.as_deref(), queued),
                (
                    source.to_string(),
                    true,
                    withdrawn.then_some(AT),
                    !withdrawn
                )
            );
        }
    }

    #[test]
    fn completion_that_disagrees_with_live_child_result_rolls_back() {
        let mut f = Fixture::new(true);
        let old = host_child(&mut f, true);
        let turn = finished_host_child(&mut f, &old);
        let report = delivered_report(&f, old.child, turn, TurnResult::Cancelled);
        let mut db = Connection::open_in_memory().unwrap();
        assert!(
            matches!(crate::flat_candidate_import::build(&f.source,&mut db),Err(crate::flat_candidate_import::Error::Ingress(Error::Submission(id))) if id==report)
        );
        assert_eq!(schema_objects(&db), 0);
    }

    #[test]
    fn host_receipt_of_deleted_child_preserves_identity_without_recreating_work() {
        let mut f = Fixture::new(true);
        let old = host_child(&mut f, false);
        let mut db = Connection::open_in_memory().unwrap();
        let report = crate::flat_candidate_import::build(&f.source, &mut db)
            .unwrap()
            .collaboration;
        assert_eq!((report.operations, report.creations), (1, 0));
        let actual:(String,String,bool,bool,bool)=db.query_row("SELECT request,receipt,EXISTS(SELECT 1 FROM session_tombstones WHERE session_id=?2),EXISTS(SELECT 1 FROM sessions WHERE id=?2),EXISTS(SELECT 1 FROM items WHERE id=?3) FROM imported_host_operations WHERE operation_id=?1",params![old.operation.to_string(),old.child.to_string(),old.input.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).unwrap();
        assert_eq!(actual, (old.request, old.receipt, true, false, false));
    }

    #[test]
    fn preserves_deleted_target_interrupt_with_original_execution_identity() {
        let mut f = Fixture::new(true);
        let old = host_child(&mut f, false);
        let operation = Uuid::new_v4();
        let turn = TurnId::new();
        let request=json!({"id":operation,"source":{"session_id":f.session,"item_id":old.source,"content_index":null},"action":{"kind":"interrupt","target":old.child}}).to_string();
        let receipt=json!({"kind":"interrupted","target":old.child,"execution":{"session_id":old.child,"turn_id":turn}}).to_string();
        f.source
            .execute(
                "INSERT INTO host_operations VALUES(?1,?2,?3,?4)",
                params![
                    f.session.to_string(),
                    operation.to_string(),
                    request,
                    receipt
                ],
            )
            .unwrap();
        let mut db = Connection::open_in_memory().unwrap();
        let report = crate::flat_candidate_import::build(&f.source, &mut db)
            .unwrap()
            .collaboration;
        assert_eq!((report.operations, report.creations), (2, 0));
        let archived: (String, String) = db
            .query_row(
                "SELECT request,receipt FROM imported_host_operations WHERE operation_id=?1",
                [operation.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(archived, (request, receipt));
        assert!(!db
            .prepare("SELECT 1 FROM branch_marks WHERE execution_id=?1")
            .unwrap()
            .exists([turn.to_string()])
            .unwrap());
    }

    #[tokio::test]
    async fn preserves_host_delivery_on_original_child_queue_with_no_dispatch() {
        let mut f = Fixture::new(true);
        let old = host_child(&mut f, true);
        let operation = Uuid::new_v4();
        let input = ItemId::from(Uuid::new_v5(
            &operation,
            format!("ash.host.input/{}", f.session).as_bytes(),
        ));
        let origin = ash_core::ItemRef {
            session_id: f.session,
            item_id: old.source,
            content_index: None,
        };
        let request=json!({"id":operation,"source":origin,"action":{"kind":"deliver","target":old.child,"task":{"input":Input::user("background"),"request_id":null},"mode":"inject"}}).to_string();
        let receipt =
            json!({"kind":"input","agent_id":old.child,"input_item_id":input}).to_string();
        let tx = f.source.transaction().unwrap();
        let turn = TurnId::new();
        let state = TurnState::Pending { first_item: input };
        tx.execute(
            "UPDATE branches SET next_queue=3 WHERE id=?1",
            [old.branch.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,?4,?5)",
            params![
                turn.to_string(),
                old.child.to_string(),
                old.branch.to_string(),
                AT,
                serde_json::to_string(&state).unwrap()
            ],
        )
        .unwrap();
        let body = ItemBody::Message {
            source: MessageSource::Agent {
                source: Reference::Item { target: origin },
            },
            content: vec![MessageContent::Text {
                text: "background".into(),
            }],
            submission: Some(Submission {
                original_branch_id: old.branch,
                original_mode: InputMode::Inject,
                queue_order: QueueOrder(2),
                created_at: AT.into(),
            }),
            reply_to: None,
        };
        tx.execute(
            "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,0,?4)",
            params![
                input.to_string(),
                old.child.to_string(),
                turn.to_string(),
                serde_json::to_string(&body).unwrap()
            ],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO host_operations VALUES(?1,?2,?3,?4)",
            params![
                f.session.to_string(),
                operation.to_string(),
                request,
                receipt
            ],
        )
        .unwrap();
        tx.commit().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut db = Connection::open(dir.path().join(FLAT_PREVIEW_DATABASE)).unwrap();
        let report = crate::flat_candidate_import::build(&f.source, &mut db)
            .unwrap()
            .collaboration;
        assert_eq!((report.operations, report.creations), (2, 1));
        let archived: (String, String) = db
            .query_row(
                "SELECT request,receipt FROM imported_host_operations WHERE operation_id=?1",
                [operation.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(archived, (request, receipt));
        let queued:(String,String,i64,String)=db.query_row("SELECT q.branch_id,q.mode,q.queue_order,s.dispatch_state FROM queue q JOIN sessions s ON s.id=q.session_id WHERE q.item_id=?1",[input.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
        assert_eq!(
            queued,
            (old.branch.to_string(), "inject".into(), 2, "paused".into())
        );
        drop(db);
        let app = ash_app::App::start_flat_preview(
            dir.path().to_owned(),
            ROUTE.into(),
            Arc::new(NoModel),
            32_768,
            Arc::default(),
            true,
        )
        .await
        .unwrap();
        let opening = app
            .watch_session(ash_app::session_publication::BranchScope {
                session_id: old.child,
                branch_id: old.branch,
            })
            .await
            .unwrap();
        let queue = &opening.snapshot().baseline.queue;
        assert!(queue.paused);
        assert_eq!(
            queue
                .entries
                .iter()
                .map(|entry| (entry.id, entry.mode))
                .collect::<Vec<_>>(),
            [(old.input, InputMode::Followup), (input, InputMode::Inject)]
        );
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn imported_host_child_is_readable_but_not_eligible_for_dispatch() {
        use ash_app::session_publication::BranchScope;
        let mut f = Fixture::new(true);
        let old = host_child(&mut f, true);
        let dir = tempfile::tempdir().unwrap();
        let mut db = Connection::open(dir.path().join(FLAT_PREVIEW_DATABASE)).unwrap();
        let report = crate::flat_candidate_import::build(&f.source, &mut db)
            .unwrap()
            .collaboration;
        assert_eq!((report.operations, report.creations), (1, 1));
        let actual:(String,String,bool)=db.query_row("SELECT request,receipt,NOT EXISTS(SELECT 1 FROM flat_agent_creations) FROM imported_host_operations WHERE operation_id=?1",[old.operation.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!(actual, (old.request, old.receipt, true));
        drop(db);
        let (send, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let app = ash_app::App::start_flat_preview(
            dir.path().to_owned(),
            ROUTE.into(),
            Arc::new(Capture(send)),
            32_768,
            Arc::default(),
            true,
        )
        .await
        .unwrap();
        let flat = &app;
        let scope = BranchScope {
            session_id: old.child,
            branch_id: old.branch,
        };
        let opening = flat.watch_session(scope).await.unwrap();
        assert!(opening.snapshot().baseline.queue.paused);
        assert_eq!(opening.snapshot().baseline.queue.entries[0].id, old.input);
        let parent = BranchScope {
            session_id: f.session,
            branch_id: f.selected,
        };
        let retry = ash_app::ChildRequest {
            source: ash_app::ChildSource {
                scope: parent,
                item: old.source,
            },
            child: old.child,
            input_item: old.input,
            name: "old worker".into(),
            input: Input::user("old task"),
            workspace: None,
        };
        assert!(matches!(
            flat.create_child(retry).await,
            Err(ash_core::AshError::App(ash_core::AppError::Conflict))
        ));
        app.resume(f.session).await.unwrap();
        let context = tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(context.current().unwrap().0.text(), "fixture input");
        assert!(
            flat.watch_session(scope)
                .await
                .unwrap()
                .snapshot()
                .baseline
                .queue
                .paused
        );
        app.drain(f.session).await.unwrap();
        app.shutdown().await.unwrap();
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn mismatched_host_input_rolls_back_the_candidate() {
        let mut f = Fixture::new(true);
        let old = host_child(&mut f, true);
        f.source
            .execute(
                "UPDATE host_operations SET request=json_set(request,'$.action.input',json(?1))",
                [serde_json::to_string(&Input::user("different task")).unwrap()],
            )
            .unwrap();
        let mut db = Connection::open_in_memory().unwrap();
        assert!(
            matches!(crate::flat_candidate_import::build(&f.source,&mut db),Err(crate::flat_candidate_import::Error::Collaboration(crate::flat_collaboration_import::Error::Operation { id,.. })) if id==old.operation)
        );
        assert_eq!(schema_objects(&db), 0);
    }

    #[test]
    fn candidate_does_not_drop_retained_host_operations() {
        let f = Fixture::new(true);
        f.source
            .execute(
                "INSERT INTO host_operations VALUES(?1,?2,'{}','{}')",
                params![f.session.to_string(), Uuid::new_v4().to_string()],
            )
            .unwrap();
        let mut db = Connection::open_in_memory().unwrap();
        assert!(matches!(
            crate::flat_candidate_import::build(&f.source, &mut db),
            Err(crate::flat_candidate_import::Error::Collaboration(
                crate::flat_collaboration_import::Error::Operation { .. }
            ))
        ));
        assert_eq!(schema_objects(&db), 0);
    }

    #[tokio::test]
    async fn candidate_reopens_with_original_input_receipt_and_branch_queues() {
        let f = Fixture::new(true);
        let source = f.source.unchecked_transaction().unwrap();
        let plan = flat_session_plan::build_snapshot(&source).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FLAT_PREVIEW_DATABASE);
        let mut target = Connection::open(&path).unwrap();
        target.pragma_update(None, "foreign_keys", true).unwrap();
        let tx = target.transaction().unwrap();
        crate::initialize_flat_preview(&tx).unwrap();
        Fixture::stage_foundation_and_schedule(&source, &tx, &plan);
        assert_eq!(stage_unpositioned(&tx, &plan).unwrap(), 3);
        assert_eq!(stage_start_receipts(&source, &tx, &plan).unwrap(), 1);
        tx.commit().unwrap();
        drop(target);
        let db = Connection::open(&path).unwrap();
        crate::verify_flat_preview(&db).unwrap();
        crate::database::validate_integrity(&db).unwrap();
        let (input, bytes, at): (String, Vec<u8>,String) = db.query_row(
            "SELECT r.input_item_id,a.data,i.withdrawn_at FROM session_starts r JOIN items i ON i.id=r.input_item_id JOIN item_images a ON a.item_id=i.id WHERE a.content_index=1",
            [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        ).unwrap();
        assert_eq!(
            (input, bytes, at),
            (f.first.to_string(), BYTES.to_vec(), AT.to_owned())
        );
        let mut statement = db
            .prepare("SELECT branch_id,item_id,queue_order,mode FROM queue ORDER BY queue_order")
            .unwrap();
        let queue: Vec<(String, String, i64, String)> = statement
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            queue,
            [
                (
                    f.selected.to_string(),
                    f.pending.to_string(),
                    5,
                    "followup".into()
                ),
                (
                    f.hidden.to_string(),
                    f.hidden_item.to_string(),
                    6,
                    "steer".into()
                )
            ]
        );
        assert!(db.execute("INSERT INTO queue(session_id,branch_id,queue_order,item_id,mode) VALUES(?1,?2,1,?3,'followup')",params![f.session.to_string(),f.selected.to_string(),f.first.to_string()]).is_err());
        drop(statement);
        drop(db);
        let app = ash_app::App::start_flat_preview(
            dir.path().to_owned(),
            ROUTE.into(),
            Arc::new(NoModel),
            32_768,
            Arc::default(),
            true,
        )
        .await
        .unwrap();
        let flat = &app;
        let scope = ash_app::session_publication::BranchScope {
            session_id: f.session,
            branch_id: f.selected,
        };
        let opening = flat.watch_session(scope).await.unwrap();
        assert_eq!(
            opening
                .snapshot()
                .baseline
                .queue
                .entries
                .iter()
                .map(|e| e.id)
                .collect::<Vec<_>>(),
            [f.pending]
        );
        drop(opening);
        let input = Input {
            content: vec![
                Content::Text("fixture input".into()),
                Content::Image {
                    media_type: "image/png".into(),
                    data: Arc::from(BYTES),
                },
            ],
        };
        let branch = app
            .start_session(f.session, f.project, ROUTE.into(), f.first, input.clone())
            .await
            .unwrap();
        assert_eq!(branch, f.selected);
        assert!(matches!(
            app.start_session(
                f.session,
                f.project,
                ROUTE.into(),
                f.first,
                Input::user("different")
            )
            .await,
            Err(ash_core::AshError::App(ash_core::AppError::Conflict))
        ));
        assert_eq!(
            flat.withdraw(f.session, f.first).await.unwrap(),
            (input, InputMode::Followup)
        );
        assert_eq!(
            flat.watch_session(scope)
                .await
                .unwrap()
                .snapshot()
                .baseline
                .queue
                .entries
                .iter()
                .map(|e| e.id)
                .collect::<Vec<_>>(),
            [f.pending]
        );
        let run = app.bot_schedule_run(f.bot, SCHEDULE, 100).await.unwrap();
        assert_eq!(run.stdout, "saved output");
        assert_eq!(run.stderr, "saved stderr");
        app.shutdown().await.unwrap();
    }

    #[test]
    fn agent_delivery_audits_sender_after_staging_and_keeps_content_slot() {
        use crate::flat_session_plan::{Branch, Cut};
        let f = Fixture::new(true);
        let source = f.source.unchecked_transaction().unwrap();
        let mut plan = flat_session_plan::build_snapshot(&source).unwrap();
        let sender = ItemId::new();
        let child = SessionId::new();
        let child_branch = BranchId::new();
        let delivery = ItemId::new();
        let sender_body = ItemBody::Message {
            source: MessageSource::Assistant,
            content: vec![MessageContent::Text {
                text: "sender".into(),
            }],
            submission: None,
            reply_to: None,
        };
        let origin = ash_core::ItemRef {
            session_id: f.session,
            item_id: sender,
            content_index: Some(0),
        };
        plan.items.clear();
        plan.branches.insert(
            child_branch,
            Branch {
                session: child,
                head: None,
                fork: None,
                provider_floor: None,
                next_position: 1,
                next_queue: 2,
            },
        );
        plan.items.insert(
            sender,
            Item {
                owner: f.selected,
                placement: Placement::Positioned {
                    turn: TurnId::new(),
                    cut: Cut(1, 3),
                },
                body: sender_body,
                provider: None,
            },
        );
        plan.items.insert(
            delivery,
            Item {
                owner: child_branch,
                placement: Placement::Pending { order: 1 },
                provider: None,
                body: ItemBody::Message {
                    source: MessageSource::Agent {
                        source: Reference::Item { target: origin },
                    },
                    content: vec![MessageContent::Text {
                        text: "deliver".into(),
                    }],
                    reply_to: None,
                    submission: Some(Submission {
                        original_branch_id: child_branch,
                        original_mode: InputMode::Followup,
                        queue_order: QueueOrder(1),
                        created_at: AT.into(),
                    }),
                },
            },
        );

        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        crate::initialize_flat_preview(&db).unwrap();
        let tx = db.transaction().unwrap();
        Fixture::stage_foundation_and_schedule(
            &source,
            &tx,
            &flat_session_plan::build_snapshot(&source).unwrap(),
        );
        tx.execute("INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,config,created_at,updated_at,usage)
            VALUES(?1,?2,?3,?3,?4,'child','{}',?5,?5,'{}')", params![child.to_string(),f.project.to_string(),f.session.to_string(),child_branch.to_string(),AT]).unwrap();
        tx.execute(
            "INSERT INTO branches(id,session_id,next_queue) VALUES(?1,?2,2)",
            params![child_branch.to_string(), child.to_string()],
        )
        .unwrap();
        assert_eq!(stage_unpositioned(&tx, &plan).unwrap(), 1);
        assert!(matches!(audit_agent_origins(&tx,&plan),Err(Error::Readback(id)) if id==delivery));
        let insert_sender = |position| {
            tx.execute("INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview) VALUES(?1,?2,?3,?4,'message','public',?5,?6)",
            params![sender.to_string(),f.session.to_string(),f.selected.to_string(),position,r#"{"source":"assistant","text":"sender","incomplete":false}"#,r#"{"source":"assistant","text":"sender","truncated":false,"incomplete":false}"#]).unwrap()
        };
        tx.execute_batch("SAVEPOINT wrong_cut").unwrap();
        insert_sender(4);
        assert!(matches!(audit_agent_origins(&tx,&plan),Err(Error::Readback(id)) if id==delivery));
        tx.execute_batch("ROLLBACK TO wrong_cut; RELEASE wrong_cut")
            .unwrap();
        insert_sender(3);
        audit_agent_origins(&tx, &plan).unwrap();
        let body: String = tx
            .query_row(
                "SELECT body FROM items WHERE id=?1",
                [delivery.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["source"], "agent");
        assert_eq!(
            body["origin"],
            json!({"kind":"item","target":{"session_id":f.session,"item_id":sender,"content_index":0}})
        );
        tx.commit().unwrap();
    }

    #[test]
    fn rejected_conversion_exports_neither_candidate_nor_backup() {
        let source = tempfile::tempdir().unwrap();
        let output = tempfile::tempdir().unwrap();
        let path = Fixture::new(false).persist(source.path());
        let before = std::fs::read(&path).unwrap();
        let candidate = output.path().join(FLAT_PREVIEW_DATABASE);
        let backup = output.path().join("source.sqlite3");
        let error = crate::prepare_flat_candidate(
            source.path(),
            Some(crate::CandidateOutput {
                candidate: &candidate,
                backup: &backup,
            }),
        )
        .unwrap_err();
        assert_eq!(
            error,
            crate::InspectionError::Candidate("input, reports and submission receipts")
        );
        assert_eq!(std::fs::read(path).unwrap(), before);
        assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), 0);
    }

    #[test]
    fn mismatched_legacy_fingerprint_rolls_back_staged_foundation_and_queue() {
        let f = Fixture::new(false);
        let source = f.source.unchecked_transaction().unwrap();
        let plan = flat_session_plan::build_snapshot(&source).unwrap();
        let mut target = Connection::open_in_memory().unwrap();
        crate::initialize_flat_preview(&target).unwrap();
        target.pragma_update(None, "foreign_keys", true).unwrap();
        let tx = target.transaction().unwrap();
        Fixture::stage_foundation_and_schedule(&source, &tx, &plan);
        stage_unpositioned(&tx, &plan).unwrap();
        assert!(
            matches!(stage_start_receipts(&source, &tx, &plan), Err(Error::Start(id)) if id == f.session)
        );
        tx.rollback().unwrap();
        let rows: i64 = target.query_row("SELECT (SELECT count(*) FROM projects)+(SELECT count(*) FROM sessions)+(SELECT count(*) FROM queue)+(SELECT count(*) FROM items)+(SELECT count(*) FROM item_images)+(SELECT count(*) FROM session_starts)+(SELECT count(*) FROM bots)+(SELECT count(*) FROM bot_schedules)+(SELECT count(*) FROM bot_schedule_runs)",[],|r|r.get(0)).unwrap();
        assert_eq!(rows, 0);
        let source_rows: i64 = source
            .query_row("SELECT count(*) FROM session_starts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(source_rows, 1);
    }
}
