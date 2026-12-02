//! Child acceptance and completion reports share their caller's Turn/Item transaction.
use super::{db, decode, encode, id, optional_id, transactions, Result, Store};
use ash_core::{
    AppError, Content, Input, InputMode, Item, ItemId, Reference, SessionId, Turn, TurnId,
    TurnKind, TurnRef, TurnState,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::sync::Arc;

pub(super) fn finish_in(tx: &Transaction<'_>, execution: &Turn) -> Result<Option<Item>> {
    let TurnState::Finished {
        execution: TurnKind::Conversation,
        result,
        ..
    } = &execution.state
    else {
        return Ok(None);
    };
    let parent = tx
        .query_row(
            "SELECT parent_id FROM sessions WHERE id=?1",
            [execution.session_id.to_string()],
            |row| optional_id::<SessionId>(row, "parent_id"),
        )
        .map_err(db)?;
    let Some(parent) = parent else {
        return Ok(None);
    };
    let parent = match super::get_session(tx, parent) {
        Ok(value) => value,
        Err(ash_core::AshError::App(AppError::NotFound)) => return Ok(None),
        Err(error) => return Err(error),
    };
    let bot = super::bots::bot_enabled(tx, parent.id)?.is_some();
    let mut content = completion_content(tx, execution.id)?;
    if bot {
        let requests = super::bots::task_sources_in(tx, execution.id)?;
        if !requests.is_empty() {
            content.insert(
                0,
                Content::Text(format!(
                    "<requests request_ids=\"{}\"/>",
                    requests
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(" ")
                )),
            );
        }
    }
    let item_id = ItemId::from(uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_OID,
        format!("ash.agent_finished/{}", execution.id).as_bytes(),
    ));
    let item = transactions::submit_in(
        tx,
        &transactions::SubmissionRequest {
            branch_id: parent.selected_branch_id,
            item_id,
            turn_id: TurnId::new(),
            input: Input { content },
            source: ash_core::MessageSource::AgentFinished {
                execution: TurnRef {
                    session_id: execution.session_id,
                    turn_id: execution.id,
                },
                result: result.clone(),
            },
            mode: if bot {
                InputMode::Followup
            } else {
                InputMode::Inject
            },
            reply_to: None,
            created_at: super::now(),
        },
    )?;
    Ok(Some(item))
}

// Read only bounded text and metadata until an attachment fits the shared input budget.
fn completion_content(c: &Connection, turn: TurnId) -> Result<Vec<Content>> {
    const TEXT_CHARS: usize = 64 * 1024;
    let text: Vec<u8> = c.query_row(
        "SELECT substr(CAST(json_extract(v.value,'$.text') AS BLOB),1,?2) FROM items i,json_each(i.body,'$.content') v WHERE i.turn_id=?1 AND i.kind='message' AND json_extract(i.body,'$.source.kind')='assistant' AND json_extract(v.value,'$.kind')='text' ORDER BY i.position DESC,CAST(v.key AS INTEGER) DESC LIMIT 1",
        params![turn.to_string(),(TEXT_CHARS*4+4) as u32], |row| row.get(0)
    ).optional().map_err(db)?.unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let mut chars = text.chars();
    let mut content = vec![Content::Text(chars.by_ref().take(TEXT_CHARS).collect())];
    if chars.next().is_some() {
        content.push(Content::Text(
            "[Final text shortened; the full response is available in the child execution]".into(),
        ));
    }
    let mut bytes = content.iter().map(Content::byte_len).sum::<usize>();
    let mut statement = c.prepare_cached("WITH attachments AS (
        SELECT i.id,i.position,CAST(v.key AS INTEGER) AS ordinal,'image' AS kind,json_extract(v.value,'$.media_type') AS media_type,NULL AS text FROM items i,json_each(i.body,'$.content') v WHERE i.turn_id=?1 AND i.kind='message' AND json_extract(i.body,'$.source.kind')='assistant' AND json_extract(v.value,'$.kind')='image'
        UNION ALL
        SELECT i.id,i.position,CAST(v.key AS INTEGER),CASE WHEN json_type(v.value,'$.Image') IS NOT NULL THEN 'image' ELSE 'text' END,json_extract(v.value,'$.Image.media_type'),json_extract(v.value,'$.Text') FROM items i,json_each(i.body,'$.progress.result.Ok.attachments') v WHERE i.turn_id=?1 AND i.kind='tool'
    ) SELECT a.id,a.ordinal,a.kind,a.media_type,CASE WHEN a.kind='image' THEN length(b.data) ELSE length(CAST(a.text AS BLOB)) END AS bytes FROM attachments a LEFT JOIN item_images b ON a.kind='image' AND b.item_id=a.id AND b.content_index=a.ordinal ORDER BY a.position,a.ordinal").map_err(db)?;
    let mut rows = statement.query([turn.to_string()]).map_err(db)?;
    while let Some(row) = rows.next().map_err(db)? {
        let item: ItemId = id(row, "id").map_err(db)?;
        let ordinal: i64 = row.get("ordinal").map_err(db)?;
        let kind: String = row.get("kind").map_err(db)?;
        let media_type: Option<String> = row.get("media_type").map_err(db)?;
        let size = super::natural(row, "bytes").map_err(db)? as usize
            + media_type.as_ref().map_or(0, String::len)
            + std::mem::size_of::<Content>();
        if bytes.saturating_add(size) >= ash_core::MAX_INPUT_BYTES - 1024 {
            content.push(Content::Text(
                "[Additional attachments available in the child execution]".into(),
            ));
            break;
        }
        let attachment = if kind == "image" {
            let data: Vec<u8> = c
                .query_row(
                    "SELECT data FROM item_images WHERE item_id=?1 AND content_index=?2",
                    params![item.to_string(), ordinal],
                    |r| r.get(0),
                )
                .map_err(db)?;
            Content::Image {
                media_type: media_type.ok_or_else(|| db("missing attachment media type"))?,
                data: data.into(),
            }
        } else {
            Content::Text(c.query_row("SELECT json_extract(body,'$.progress.result.Ok.attachments[' || ?2 || '].Text') FROM items WHERE id=?1",params![item.to_string(),ordinal],|r|r.get(0)).map_err(db)?)
        };
        bytes += size;
        content.push(attachment);
    }
    Ok(content)
}

pub(crate) struct AgentCreation {
    pub source: Reference,
    pub spec: serde_json::Value,
    pub initial: (ItemId, Input),
    pub request: Option<ItemId>,
    pub operation: Option<crate::operations::HostOperation>,
    pub workspace: Option<ash_core::ProjectId>,
}

pub(super) fn tool_creation(
    c: &Connection,
    source: &ash_core::InvocationRef,
    spec: &serde_json::Value,
) -> Result<Option<crate::AgentReceipt>> {
    let saved = c.query_row("SELECT session_id,input_id,request,source FROM agent_creations WHERE source_session=?1 AND tool_item_id=?2",params![source.session_id.to_string(),source.tool_item_id.to_string()], |row| Ok((id::<SessionId>(row,"session_id")?,id::<ItemId>(row,"input_id")?,decode::<serde_json::Value>(row.get("request")?)?,decode::<super::creation_source::CreationSource>(row.get("source")?)?))).optional().map_err(db)?;
    match saved {
        Some((
            agent_id,
            input_item_id,
            request,
            super::creation_source::CreationSource::Tool { invocation },
        )) if request == *spec && invocation == *source => Ok(Some(crate::AgentReceipt {
            agent_id,
            input_item_id,
        })),
        Some(_) => Err(AppError::Conflict.into()),
        None => Ok(None),
    }
}
impl Store {
    #[cfg(test)]
    pub async fn tool_creation_exists(&self, source: ash_core::InvocationRef) -> Result<bool> {
        self.read(move |c| c.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_creations WHERE source_session=?1 AND tool_item_id=?2 AND tool_turn_id=?3)",
            params![source.session_id.to_string(),source.tool_item_id.to_string(),source.turn_id.to_string()],
            |row|row.get(0),
        ).map_err(db)).await
    }
    #[cfg(test)]
    pub async fn create_agent_operation(
        &self,
        value: crate::Session,
        creation: AgentCreation,
    ) -> Result<(crate::Session, Arc<Item>, bool)> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let result = create_in(&tx, value, creation)?;
            tx.commit().map_err(db)?;
            Ok(result)
        })
        .await
    }
}

pub(super) fn create_in(
    tx: &Transaction<'_>,
    value: crate::Session,
    creation: AgentCreation,
) -> Result<(crate::Session, Arc<Item>, bool)> {
    let AgentCreation {
        source,
        spec,
        initial,
        request,
        operation,
        workspace,
    } = creation;
    let creation_source = match &source {
        Reference::Invocation { target } => {
            if let Some(receipt) = tool_creation(tx, target, &spec)? {
                return Ok((
                    super::get_session(tx, receipt.agent_id)?,
                    Arc::new(transactions::get_item(tx, receipt.input_item_id)?),
                    false,
                ));
            }
            super::creation_source::CreationSource::Tool {
                invocation: target.clone(),
            }
        }
        Reference::Item { target } => {
            let operation = operation.as_ref().ok_or(AppError::Conflict)?;
            super::operations::validate_source(tx, target)?;
            super::creation_source::CreationSource::Host {
                operation_id: operation.id,
                source: target.clone(),
            }
        }
        _ => return Err(AppError::Forbidden.into()),
    };
    let owner = match &creation_source {
        super::creation_source::CreationSource::Tool { invocation } => invocation.session_id,
        super::creation_source::CreationSource::Host { source, .. } => source.session_id,
    };
    if let Some(request) = request {
        super::bots::validate_request_in(tx, owner, request)?;
    }
    // Host and active tools share this limit; neither may reserve a slot by
    // counting outside the transaction that creates the child.
    let count: i64 = tx
        .query_row(
            "SELECT count(*) FROM sessions WHERE root_id=?1",
            [value.root_id.to_string()],
            |row| row.get(0),
        )
        .map_err(db)?;
    if count >= 200 {
        return Err(AppError::Overloaded.into());
    }
    super::create_session_in(tx, &value, workspace)?;
    let input = transactions::submit_in(
        tx,
        &transactions::SubmissionRequest {
            branch_id: value.selected_branch_id,
            item_id: initial.0,
            turn_id: TurnId::new(),
            input: initial.1,
            source: ash_core::MessageSource::Agent { source },
            mode: InputMode::Followup,
            reply_to: None,
            created_at: super::now(),
        },
    )?;
    tx.execute("INSERT INTO agent_creations(session_id,source_session,source,input_id,request) VALUES(?1,?2,?3,?4,?5)", params![value.id.to_string(),owner.to_string(),encode(&creation_source)?,input.id.to_string(),encode(&spec)?]).map_err(db)?;
    if let Some(request) = request {
        super::bots::associate_task_in(tx, input.id, request)?;
    }
    if let Some(operation) = operation {
        super::operations::record(
            tx,
            &operation,
            &crate::operations::OperationReceipt::Input(crate::AgentReceipt {
                agent_id: value.id,
                input_item_id: input.id,
            }),
        )?;
    }
    Ok((value, Arc::new(input), true))
}
