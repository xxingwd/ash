//! Child creation idempotency and execution completion routing.
use super::{db, decode, encode, id, messages, optional_id, Result, Store};
use ash_core::{
    AppError, Content, Input, InputMode, Message, MessageId, MessageRef, PartId, SessionId,
};
use rusqlite::{params, OptionalExtension, Transaction};
use std::sync::Arc;

pub(super) fn finish_in(tx: &Transaction<'_>, execution: &Message) -> Result<Option<Message>> {
    if execution.kind() != ash_core::MessageKind::Normal {
        return Ok(None);
    }
    let parent_id = tx
        .query_row(
            "SELECT parent_id FROM sessions WHERE id=?1",
            [execution.session_id.to_string()],
            |row| optional_id::<SessionId>(row, "parent_id"),
        )
        .map_err(db)?;
    let Some(parent_id) = parent_id else {
        return Ok(None);
    };
    let parent = match super::get_session(tx, parent_id) {
        Ok(parent) => parent,
        Err(ash_core::AshError::App(AppError::NotFound)) => return Ok(None),
        Err(error) => return Err(error),
    };
    let Some(result) = execution.result() else {
        return Err(AppError::Conflict.into());
    };
    let mut content = completion_content(tx, execution.id)?;
    let bot = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM bots WHERE session_id=?1)",
            [parent_id.to_string()],
            |r| r.get::<_, bool>(0),
        )
        .map_err(db)?;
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
    let id = MessageId::from(uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_OID,
        format!("ash.agent_finished/{}", execution.id).as_bytes(),
    ));
    let notice = messages::enqueue_in(
        tx,
        messages::Submission {
            mode: if bot {
                InputMode::Followup
            } else {
                InputMode::Inject
            },
            id,
            branch_id: parent.selected_branch_id,
            input: Input { content },
            origin: ash_core::InputOrigin::AgentFinished {
                execution: execution.reference(None),
                result: result.clone(),
            },
            reply_to: None,
            created_at: super::now(),
        },
    )?;
    Ok(Some(notice.message))
}

// These reads share the terminal transaction, but never restore tool parameters,
// output text, Provider data or images outside the notification's remaining budget.
fn completion_content(tx: &Transaction<'_>, execution: MessageId) -> Result<Vec<Content>> {
    const TEXT_CHARS: usize = 64 * 1024;
    let text: Vec<u8> = tx
        .query_row(
            "SELECT substr(CAST(json_extract(payload,'$.text') AS BLOB),1,?2)
         FROM message_parts WHERE message_id=?1 AND kind='text' ORDER BY position DESC LIMIT 1",
            params![execution.to_string(), (TEXT_CHARS * 4 + 4) as u32],
            |row| row.get(0),
        )
        .optional()
        .map_err(db)?
        .unwrap_or_default();
    // The byte prefix contains at least TEXT_CHARS + 1 complete Unicode scalars
    // when shortened. A possibly cut final scalar cannot enter the retained text.
    let text = String::from_utf8_lossy(&text);
    let mut chars = text.chars();
    let mut content = vec![Content::Text(chars.by_ref().take(TEXT_CHARS).collect())];
    if chars.next().is_some() {
        content.push(Content::Text(
            "[Final text shortened; the full response is available in the child execution]".into(),
        ));
    }
    let mut bytes = content.iter().map(Content::byte_len).sum::<usize>();
    let mut statement = tx
        .prepare_cached(
            r#"
        WITH attachments AS (
            SELECT p.id,p.position,0 AS ordinal,0 AS image_position,'image' AS kind,
                json_extract(p.payload,'$.media_type') AS media_type,NULL AS text_bytes
            FROM message_parts p WHERE p.message_id=?1 AND p.kind='image'
            UNION ALL
            SELECT p.id,p.position,CAST(a.key AS INTEGER),
                sum(json_type(a.value,'$.Image') IS NOT NULL) OVER (
                    PARTITION BY p.id ORDER BY CAST(a.key AS INTEGER)) - 1,
                CASE WHEN json_type(a.value,'$.Image') IS NOT NULL THEN 'image' ELSE 'text' END,
                json_extract(a.value,'$.Image.media_type'),
                length(CAST(json_extract(a.value,'$.Text') AS BLOB))
            FROM message_parts p,json_each(p.result_payload,'$.Ok.attachments') a
            WHERE p.message_id=?1 AND p.kind='tool'
        )
        SELECT a.*,CASE WHEN a.kind='image' THEN length(i.data) ELSE a.text_bytes END AS bytes
        FROM attachments a LEFT JOIN part_images i ON a.kind='image'
            AND i.part_id=a.id AND i.position=a.image_position
        ORDER BY a.position,a.ordinal
    "#,
        )
        .map_err(db)?;
    let mut rows = statement.query([execution.to_string()]).map_err(db)?;
    while let Some(row) = rows.next().map_err(db)? {
        let part: PartId = id(row, "id").map_err(db)?;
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
            let position: i64 = row.get("image_position").map_err(db)?;
            let data: Vec<u8> = tx
                .query_row(
                    "SELECT data FROM part_images WHERE part_id=?1 AND position=?2",
                    params![part.to_string(), position],
                    |row| row.get(0),
                )
                .map_err(db)?;
            Content::Image {
                media_type: media_type.ok_or_else(|| db("missing attachment media type"))?,
                data: data.into(),
            }
        } else {
            let ordinal: i64 = row.get("ordinal").map_err(db)?;
            Content::Text(
                tx.query_row(
                    "SELECT json_extract(result_payload,'$.Ok.attachments[' || ?2 || '].Text')
                 FROM message_parts WHERE id=?1",
                    params![part.to_string(), ordinal],
                    |row| row.get(0),
                )
                .map_err(db)?,
            )
        };
        bytes += size;
        content.push(attachment);
    }
    Ok(content)
}

pub(crate) struct AgentCreation {
    pub source: MessageRef,
    pub spec: serde_json::Value,
    pub initial: (MessageId, Input),
    pub request: Option<MessageId>,
    pub operation: Option<crate::operations::HostOperation>,
}
impl Store {
    #[cfg(test)]
    pub async fn create_agent(
        &self,
        value: crate::Session,
        source: MessageRef,
        spec: serde_json::Value,
        initial: (MessageId, Input),
    ) -> Result<(crate::Session, Arc<Message>, bool)> {
        self.create_agent_for_request(value, source, spec, initial, None)
            .await
    }
    #[cfg(test)]
    pub async fn create_agent_for_request(
        &self,
        value: crate::Session,
        source: MessageRef,
        spec: serde_json::Value,
        initial: (MessageId, Input),
        request: Option<MessageId>,
    ) -> Result<(crate::Session, Arc<Message>, bool)> {
        self.create_agent_operation(
            value,
            AgentCreation {
                source,
                spec,
                initial,
                request,
                operation: None,
            },
        )
        .await
    }
    pub async fn create_agent_operation(
        &self,
        value: crate::Session,
        creation: AgentCreation,
    ) -> Result<(crate::Session, Arc<Message>, bool)> {
        self.call(move |c| {
            let AgentCreation { source, spec, initial, request, operation } = creation;
            let tx = c.transaction().map_err(db)?;
            if let Some(operation) = &operation { super::operations::validate_source(&tx, &operation.source)?; }
            let previous = tx
                .query_row(
                    "SELECT session_id,source_session,input_id,request FROM agent_creations
                 WHERE session_id=?1 OR (source_session=?2 AND source_part=?3) OR (source_session=?2 AND source_operation=?4)",
                    params![
                        value.id.to_string(),
                        source.session_id.to_string(),
                        source.part_id.map(|id| id.to_string()),
                        operation.as_ref().map(|operation| operation.id.0.to_string())
                    ],
                    |row| {
                        Ok((
                            id::<SessionId>(row, "session_id")?,
                            id::<SessionId>(row, "source_session")?,
                            decode::<serde_json::Value>(row.get("request")?)?,
                            optional_id::<MessageId>(row, "input_id")?,
                        ))
                    },
                )
                .optional()
                .map_err(db)?;
            if let Some((id, owner, request, input_id)) = previous {
                if id != value.id
                    || owner != source.session_id
                    || request != spec
                    || input_id != Some(initial.0)
                {
                    return Err(AppError::Conflict.into());
                }
                let session = super::get_session(&tx, value.id)?;
                let input = Arc::new(messages::message(&tx, initial.0)?);
                return Ok((session, input, false));
            }
            match super::get_session(&tx, value.id) {
                Ok(_) => return Err(AppError::Conflict.into()),
                Err(ash_core::AshError::App(AppError::NotFound)) => {}
                Err(error) => return Err(error),
            }
            if let Some(request) = request {
                super::bots::validate_request_in(&tx, source.session_id, request)?;
            }
            super::create_session_in(&tx, &value)?;
            let input = Arc::new(
                messages::enqueue_in(
                    &tx,
                    messages::Submission {
                        mode: InputMode::Followup,
                        id: initial.0,
                        branch_id: value.selected_branch_id,
                        input: initial.1,
                        origin: ash_core::InputOrigin::Agent {
                            source: source.clone(),
                        },
                        reply_to: None,
                        created_at: super::now(),
                    },
                )?
                .message,
            );
            tx.execute(
                "INSERT INTO agent_creations(session_id,source_session,source_part,request,input_id,source_operation)
                 VALUES(?1,?2,?3,?4,?5,?6)",
                params![
                    value.id.to_string(),
                    source.session_id.to_string(),
                    source.part_id.map(|id| id.to_string()),
                    encode(&spec)?,
                    input.id.to_string(),
                    operation.as_ref().map(|operation| operation.id.0.to_string())
                ],
            )
            .map_err(db)?;
            if let Some(request) = request {
                super::bots::associate_task_in(&tx, input.id, request)?;
            }
            if let Some(operation) = &operation {
                super::operations::record(&tx, operation, &crate::operations::OperationReceipt::Input(crate::AgentReceipt { agent_id: value.id, message_id: input.id }))?;
            }
            tx.commit().map_err(db)?;
            Ok((value, input, true))
        })
        .await
    }
}
