//! Reliable Agent request routing, sharing the Message queue and transaction.
use super::{db, decode, encode, id, messages, optional_id, query, Result, Store};
use ash_core::{
    AppError, Content, Delivery, Input, Message, MessageId, MessageRef, MessageResult, PartBody,
    ReplyMode, SessionId,
};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub(crate) struct AgentRequest {
    pub id: MessageId,
    pub target_session: SessionId,
    pub source: MessageRef,
    pub mode: ReplyMode,
    pub notification_id: MessageId,
    pub result: Option<MessageResult>,
    pub execution_id: Option<MessageId>,
}

fn row(row: &Row<'_>) -> rusqlite::Result<AgentRequest> {
    Ok(AgentRequest {
        id: id(row, "input_id")?,
        target_session: id(row, "target_session")?,
        source: decode(row.get("source")?)?,
        mode: match row.get::<_, String>("mode")?.as_str() {
            "none" => ReplyMode::None,
            "sync" => ReplyMode::Sync,
            "async" => ReplyMode::Async,
            _ => return Err(rusqlite::Error::InvalidQuery),
        },
        notification_id: id(row, "notification_id")?,
        result: row
            .get::<_, Option<String>>("result")?
            .map(decode)
            .transpose()?,
        execution_id: optional_id(row, "execution_id")?,
    })
}
fn request(c: &Connection, input: MessageId) -> Result<AgentRequest> {
    c.query_row(
        "SELECT * FROM agent_requests WHERE input_id=?1",
        [input.to_string()],
        row,
    )
    .optional()
    .map_err(db)?
    .ok_or_else(|| AppError::NotFound.into())
}

pub(super) fn enqueue_in(
    tx: &Transaction<'_>,
    submission: messages::Submission,
    mode: ReplyMode,
) -> Result<(Message, bool)> {
    let source = submission.source.clone().ok_or(AppError::Forbidden)?;
    if let Some(existing) = tx
        .query_row(
            "SELECT * FROM agent_requests WHERE input_id=?1",
            [submission.id.to_string()],
            row,
        )
        .optional()
        .map_err(db)?
    {
        let input = messages::message(tx, existing.id)?;
        if existing.source.session_id != source.session_id
            || existing.mode != mode
            || input.branch_id != submission.branch_id
            || input.input_content() != submission.input
            || input.reply_to != submission.reply_to
        {
            return Err(AppError::Conflict.into());
        }
        return Ok((input, false));
    }
    let value = messages::enqueue_in(tx, submission)?;
    if !value.inserted {
        return Err(AppError::Conflict.into());
    }
    tx.execute("INSERT INTO agent_requests(input_id,source_session,target_session,mode,source,notification_id) VALUES(?1,?2,?3,?4,?5,?6)",params![
        value.message.id.to_string(),source.session_id.to_string(),value.message.session_id.to_string(),
        match mode { ReplyMode::None => "none", ReplyMode::Sync => "sync", ReplyMode::Async => "async" },
        encode(&source)?,MessageId::new().to_string(),
    ]).map_err(db)?;
    Ok((value.message, true))
}

fn complete_in(
    tx: &Transaction<'_>,
    request: &AgentRequest,
    result: &MessageResult,
    execution: Option<&Message>,
) -> Result<()> {
    if request.result.is_some() {
        return Ok(());
    }
    tx.execute(
        "UPDATE agent_requests SET result=?2,execution_id=?3 WHERE input_id=?1 AND result IS NULL",
        params![
            request.id.to_string(),
            encode(result)?,
            execution.map(|message| message.id.to_string())
        ],
    )
    .map_err(db)?;
    if request.mode == ReplyMode::None {
        return Ok(());
    }
    let target = match super::get_session(tx, request.source.session_id) {
        Ok(target) => target,
        Err(ash_core::AshError::App(AppError::NotFound)) => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut content = vec![Content::Text(format!(
        "<agent_result request_id=\"{}\" status='{}'>",
        request.id,
        encode(result)?
    ))];
    if let Some(execution) = execution {
        // The final text is the response. Intermediate text and tool output stay
        // in the child's history rather than being duplicated into every reply.
        if let Some(text) = execution
            .parts
            .iter()
            .rev()
            .find_map(|part| match &part.body {
                PartBody::Text { text } => Some(text),
                _ => None,
            })
        {
            if !text.is_empty() {
                content.push(Content::Text(text.clone()));
            }
        }
        content.extend(execution.parts.iter().flat_map(|part| match &part.body {
            PartBody::Image {
                media_type, data, ..
            } => vec![Content::Image {
                media_type: media_type.clone(),
                data: data.clone(),
            }],
            PartBody::Tool {
                progress:
                    ash_core::ToolProgress::Finished {
                        result: Ok(output), ..
                    },
                ..
            } => output.attachments.clone(),
            _ => Vec::new(),
        }));
    }
    content.push(Content::Text("</agent_result>".into()));
    messages::enqueue_in(
        tx,
        messages::Submission {
            id: request.notification_id,
            branch_id: target.selected_branch_id,
            input: Input { content },
            source: Some(MessageRef {
                session_id: request.target_session,
                message_id: execution.map_or(request.id, |message| message.id),
                part_id: None,
            }),
            reply_to: Some(MessageRef {
                session_id: request.target_session,
                message_id: request.id,
                part_id: None,
            }),
            created_at: super::now(),
        },
    )?;

    Ok(())
}

pub(super) fn finish_in(tx: &Transaction<'_>, execution: &Message) -> Result<()> {
    let Some(input) = execution.parent_id else {
        return Ok(());
    };
    let request = tx
        .query_row(
            "SELECT * FROM agent_requests WHERE input_id=?1",
            [input.to_string()],
            row,
        )
        .optional()
        .map_err(db)?;
    if let (Some(request), Some(result)) = (request, execution.result()) {
        complete_in(tx, &request, result, Some(execution))?;
    }
    Ok(())
}

pub(super) fn recover_in(tx: &Transaction<'_>) -> Result<()> {
    let requests = query(
        tx,
        "SELECT * FROM agent_requests WHERE result IS NULL",
        [],
        row,
    )?;
    for request in requests {
        if let Ok(input) = messages::message(tx, request.id) {
            if let Some(Delivery::Claimed { by }) = input.delivery() {
                let execution = messages::message(tx, *by)?;
                if let Some(result) = execution.result() {
                    complete_in(tx, &request, result, Some(&execution))?;
                }
            }
        }
    }
    Ok(())
}

pub(super) fn delete_targets_in(tx: &Transaction<'_>, targets: &[crate::Session]) -> Result<()> {
    for target in targets {
        let requests = query(
            tx,
            "SELECT * FROM agent_requests WHERE target_session=?1 AND result IS NULL",
            [target.id.to_string()],
            row,
        )?;
        for request in requests {
            complete_in(tx, &request, &MessageResult::Cancelled, None)?;
        }
    }
    Ok(())
}

impl Store {
    pub async fn agent_request(&self, input: MessageId) -> Result<AgentRequest> {
        self.call(move |c| request(c, input)).await
    }

    pub async fn send_agent_request(
        &self,
        branch_id: ash_core::BranchId,
        id: MessageId,
        input: Input,
        source: MessageRef,
        reply_to: Option<MessageRef>,
        mode: ReplyMode,
    ) -> Result<(Arc<Message>, bool)> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let (message, fresh) = enqueue_in(
                &tx,
                messages::Submission {
                    id,
                    branch_id,
                    input,
                    source: Some(source),
                    reply_to,
                    created_at: super::now(),
                },
                mode,
            )?;
            tx.commit().map_err(db)?;
            Ok((Arc::new(message), fresh))
        })
        .await
    }

    pub async fn cancel_agent_request(&self, input: MessageId) -> Result<AgentRequest> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let value = request(&tx, input)?;
            if value.result.is_none() {
                let mut message = messages::message(&tx, input)?;
                if message.is_pending() {
                    let at = super::now();
                    message.withdraw_request(at.clone())?;
                    tx.execute(
                        "UPDATE messages SET delivery_kind='withdrawn',delivery_at=?2 WHERE id=?1",
                        params![input.to_string(), at],
                    )
                    .map_err(db)?;
                    messages::revise(&tx, message.session_id)?;
                    complete_in(&tx, &value, &MessageResult::Cancelled, None)?;
                }
            }
            let value = request(&tx, input)?;
            tx.commit().map_err(db)?;
            Ok(value)
        })
        .await
    }

    pub async fn request_notifications(&self) -> Result<Vec<(AgentRequest, Arc<Message>)>> {
        self.call(|c| {
            let requests = query(
                c,
                "SELECT r.* FROM agent_requests r JOIN messages m ON m.id=r.notification_id
                 WHERE r.result IS NOT NULL AND m.delivery_kind='queued'",
                [],
                row,
            )?;
            requests
                .into_iter()
                .map(|request| {
                    let message = messages::message(c, request.notification_id)?;
                    Ok((request, Arc::new(message)))
                })
                .collect()
        })
        .await
    }

    pub async fn create_agent(
        &self,
        value: crate::Session,
        source: MessageRef,
        spec: serde_json::Value,
        initial: Option<(MessageId, Input, Option<MessageRef>, ReplyMode)>,
    ) -> Result<(crate::Session, Option<Arc<Message>>, bool)> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let previous = tx
                .query_row(
                    "SELECT session_id,source_session,input_id,request FROM agent_creations
                 WHERE session_id=?1 OR (source_session=?2 AND source_part=?3)",
                    params![
                        value.id.to_string(),
                        source.session_id.to_string(),
                        source.part_id.map(|id| id.to_string())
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
                    || input_id != initial.as_ref().map(|(id, _, _, _)| *id)
                {
                    return Err(AppError::Conflict.into());
                }
                let session = super::get_session(&tx, value.id)?;
                let input = initial
                    .map(|(id, _, _, _)| messages::message(&tx, id).map(Arc::new))
                    .transpose()?;
                return Ok((session, input, false));
            }
            match super::get_session(&tx, value.id) {
                Ok(_) => return Err(AppError::Conflict.into()),
                Err(ash_core::AshError::App(AppError::NotFound)) => {}
                Err(error) => return Err(error),
            }
            super::create_session_in(&tx, &value)?;
            let input = initial
                .map(|(id, input, reply_to, mode)| {
                    let submission = messages::Submission {
                        id,
                        branch_id: value.selected_branch_id,
                        input,
                        source: Some(source.clone()),
                        reply_to,
                        created_at: super::now(),
                    };
                    enqueue_in(&tx, submission, mode).map(|(message, _)| Arc::new(message))
                })
                .transpose()?;
            tx.execute(
                "INSERT INTO agent_creations(session_id,source_session,source_part,request,input_id)
                 VALUES(?1,?2,?3,?4,?5)",
                params![
                    value.id.to_string(),
                    source.session_id.to_string(),
                    source.part_id.map(|id| id.to_string()),
                    encode(&spec)?,
                    input.as_ref().map(|message|message.id.to_string())
                ],
            )
            .map_err(db)?;
            tx.commit().map_err(db)?;
            Ok((value, input, true))
        })
        .await
    }
}
