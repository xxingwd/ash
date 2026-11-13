//! Bot roots, channel bindings, inbound deduplication and outbound delivery intents.
//! A Bot is its existing root Session; this module adds no second Agent lifecycle.
use super::{db, decode, encode, get_session, id, messages, now, query, session, Result, Store};
use crate::bots::{
    ChannelConfiguration, ChannelDelivery, ChannelInput, ChannelTransport, CreateBot,
    DeliveryOutcome, DeliveryState,
};
use crate::Session;
use ash_core::{
    AppError, AshError, BranchId, Input, InputMode, InputOrigin, Message, MessageId, MessageRef,
    SessionId,
};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use std::sync::Arc;

// Inbound identity is canonical per channel and external event id. The unique
// index is only a backstop; reads still validate the original request content.
pub(super) const SCHEMA: &str = include_str!("bots.sql");

const CONFIG_BYTES: usize = 64 * 1024;
const IDENTITY_BYTES: usize = 512;
const SENDER_BYTES: usize = 256;
const DELIVERY_ID_BYTES: usize = 128;
const DELIVERY_TEXT_BYTES: usize = 64 * 1024;
const REPLY_CONTEXT_BYTES: usize = 16 * 1024;
const CURSOR_BYTES: usize = 16 * 1024;
const ALLOWED_SENDERS: usize = 64;
const DELIVERY_LIMIT: usize = 200;

fn bounded(value: &str, limit: usize) -> Result<()> {
    if value.len() > limit {
        return Err(AppError::PayloadTooLarge.into());
    }
    Ok(())
}

fn bounded_optional(value: &Option<String>, limit: usize) -> Result<()> {
    match value {
        Some(value) => bounded(value, limit),
        None => Ok(()),
    }
}

fn required(value: &str, limit: usize) -> Result<()> {
    if value.is_empty() {
        return Err(AppError::Conflict.into());
    }
    bounded(value, limit)
}

fn bot_row(row: &Row<'_>) -> rusqlite::Result<(Session, bool)> {
    Ok((session(row)?, row.get("enabled")?))
}

fn channel_row(row: &Row<'_>) -> rusqlite::Result<ChannelConfiguration> {
    let identifier: String = row.get("id")?;
    let bot: SessionId = id(row, "bot_id")?;
    let enabled: bool = row.get("enabled")?;
    let config: ChannelConfiguration = decode(row.get("config")?)?;
    // The column is authoritative for the foreign key and the claim guard.
    if config.id != identifier || config.bot_id != bot || config.enabled != enabled {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(config)
}

fn delivery_row(row: &Row<'_>) -> rusqlite::Result<ChannelDelivery> {
    Ok(ChannelDelivery {
        id: row.get("id")?,
        channel_id: row.get("channel_id")?,
        input_id: id(row, "input_id")?,
        external_id: row.get("external_id")?,
        conversation: row.get("conversation")?,
        reply_context: row.get("reply_context")?,
        sequence: super::natural(row, "sequence")?.try_into().map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Integer,
                Box::new(e),
            )
        })?,
        text: row.get("text")?,
        state: match row.get::<_, String>("state")?.as_str() {
            "pending" => DeliveryState::Pending,
            "sending" => DeliveryState::Sending,
            "sent" => DeliveryState::Sent,
            "failed" => DeliveryState::Failed,
            "unknown" => DeliveryState::Unknown,
            _ => return Err(rusqlite::Error::InvalidQuery),
        },
        attempts: super::natural(row, "attempts")?.try_into().map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Integer,
                Box::new(e),
            )
        })?,
        receipt: row.get("receipt")?,
        error: row.get("error")?,
    })
}

fn bot(c: &Connection, id: SessionId) -> Result<(Session, bool)> {
    c.query_row(
        "SELECT s.*,b.enabled FROM bots b JOIN sessions s ON s.id=b.session_id WHERE b.session_id=?1",
        [id.to_string()],
        bot_row,
    )
    .optional()
    .map_err(db)?
    .ok_or_else(|| AppError::NotFound.into())
}

fn channel(c: &Connection, id: &str) -> Result<ChannelConfiguration> {
    c.query_row("SELECT * FROM channels WHERE id=?1", [id], channel_row)
        .optional()
        .map_err(db)?
        .ok_or_else(|| AppError::NotFound.into())
}

fn delivery(c: &Connection, id: &str) -> Result<ChannelDelivery> {
    c.query_row(
        "SELECT * FROM channel_deliveries WHERE id=?1",
        [id],
        delivery_row,
    )
    .optional()
    .map_err(db)?
    .ok_or_else(|| AppError::NotFound.into())
}

pub(super) fn bots(c: &Connection) -> Result<Vec<(Session, bool)>> {
    query(
        c,
        "SELECT s.*,b.enabled FROM bots b JOIN sessions s ON s.id=b.session_id ORDER BY s.id",
        [],
        bot_row,
    )
}

pub(super) fn bot_enabled(c: &Connection, id: SessionId) -> Result<Option<bool>> {
    c.query_row(
        "SELECT enabled FROM bots WHERE session_id=?1",
        [id.to_string()],
        |row| row.get(0),
    )
    .optional()
    .map_err(db)
}

pub(super) fn bot_creation(c: &Connection, id: SessionId) -> Result<Option<CreateBot>> {
    c.query_row(
        "SELECT creation_spec FROM bots WHERE session_id=?1",
        [id.to_string()],
        |row| decode(row.get(0)?),
    )
    .optional()
    .map_err(db)
}

pub(super) fn create_bot(
    c: &mut Connection,
    value: Session,
    enabled: bool,
    request: CreateBot,
) -> Result<()> {
    // A Bot owns the root Session; child sessions are tasks, never bots.
    if value.parent_id.is_some()
        || value.root_id != value.id
        || request.id != value.id
        || request.project_id != value.project_id
    {
        return Err(AppError::Conflict.into());
    }
    let spec = encode(&request)?;
    bounded(&spec, CONFIG_BYTES)?;
    let tx = c.transaction().map_err(db)?;
    if let Some(existing) = bot_creation(&tx, value.id)? {
        // Runtime configuration and enablement may have changed since creation.
        return if existing == request {
            Ok(())
        } else {
            Err(AppError::Conflict.into())
        };
    }
    match get_session(&tx, value.id) {
        Ok(_) => return Err(AppError::Conflict.into()),
        Err(AshError::App(AppError::NotFound)) => {}
        Err(error) => return Err(error),
    }
    super::create_session_in(&tx, &value)?;
    tx.execute(
        "INSERT INTO bots(session_id,enabled,creation_spec) VALUES(?1,?2,?3)",
        params![value.id.to_string(), enabled, spec],
    )
    .map_err(db)?;
    tx.commit().map_err(db)?;
    Ok(())
}

/// Persist bot configuration and scheduler enablement under the session revision.
pub(super) fn update_bot(
    c: &mut Connection,
    value: Session,
    enabled: bool,
    expected: u64,
) -> Result<()> {
    let tx = c.transaction().map_err(db)?;
    let (previous, _) = bot(&tx, value.id)?;
    if value.root_id != previous.root_id
        || value.project_id != previous.project_id
        || value.parent_id != previous.parent_id
    {
        return Err(AppError::Conflict.into());
    }
    if previous.config.model != value.config.model {
        tx.execute("UPDATE branches SET provider_floor=coalesce((SELECT depth FROM messages WHERE id=branches.head_message_id),-1) WHERE session_id=?1", [value.id.to_string()]).map_err(db)?;
    }
    let changed = tx
        .execute(
            "UPDATE sessions SET config=?2,archived=?3,title=?4,revision=revision+1 WHERE id=?1 AND revision=?5",
            params![
                value.id.to_string(),
                encode(&value.config)?,
                value.archived,
                value.title,
                super::integer(expected)?
            ],
        )
        .map_err(db)?;
    if changed != 1 {
        return Err(AppError::Conflict.into());
    }
    tx.execute(
        "UPDATE bots SET enabled=?2 WHERE session_id=?1",
        params![value.id.to_string(), enabled],
    )
    .map_err(db)?;
    tx.commit().map_err(db)?;
    Ok(())
}

pub(super) fn channels(
    c: &Connection,
    bot: Option<SessionId>,
) -> Result<Vec<ChannelConfiguration>> {
    query(
        c,
        "SELECT * FROM channels WHERE (?1 IS NULL OR bot_id=?1) ORDER BY id",
        params![bot.map(|value| value.to_string())],
        channel_row,
    )
}

fn validate_transport(transport: &ChannelTransport) -> Result<()> {
    // Configuration holds identifiers and environment variable names only; no
    // secret value is ever serialized into the database.
    match transport {
        ChannelTransport::Local => Ok(()),
        ChannelTransport::Feishu {
            app_id,
            app_secret_env,
            verification_token_env,
            bot_open_id,
        } => {
            required(app_id, SENDER_BYTES)?;
            required(app_secret_env, SENDER_BYTES)?;
            required(verification_token_env, SENDER_BYTES)?;
            required(bot_open_id, SENDER_BYTES)
        }
        ChannelTransport::Qq {
            app_id,
            app_secret_env,
        } => {
            required(app_id, SENDER_BYTES)?;
            required(app_secret_env, SENDER_BYTES)
        }
        ChannelTransport::Weixin {
            bot_token_env,
            bot_id,
        } => {
            required(bot_token_env, SENDER_BYTES)?;
            required(bot_id, SENDER_BYTES)
        }
    }
}

pub(super) fn save_channel(c: &mut Connection, value: ChannelConfiguration) -> Result<()> {
    required(&value.id, SENDER_BYTES)?;
    required(&value.name, SENDER_BYTES)?;
    required(&value.conversation, IDENTITY_BYTES)?;
    validate_transport(&value.transport)?;
    if matches!(value.transport, ChannelTransport::Qq { .. })
        && !value.conversation.starts_with("group:")
        && !value.conversation.starts_with("c2c:")
    {
        return Err(AshError::Config(
            "QQ conversation must be group:<id> or c2c:<id>".into(),
        ));
    }
    if value.allowed_senders.len() > ALLOWED_SENDERS {
        return Err(AppError::PayloadTooLarge.into());
    }
    for sender in &value.allowed_senders {
        required(sender, SENDER_BYTES)?;
    }
    let config = encode(&value)?;
    if config.len() > CONFIG_BYTES {
        return Err(AppError::PayloadTooLarge.into());
    }
    let tx = c.transaction().map_err(db)?;
    match bot(&tx, value.bot_id) {
        Ok(_) => {}
        Err(AshError::App(AppError::NotFound)) => {
            return Err(AppError::NotFound.into());
        }
        Err(error) => return Err(error),
    }
    // Disabled channels still own their Bot's binding. Re-enabling an old
    // channel must never silently create a second source for the same Bot.
    let other_binding = tx
        .query_row(
            "SELECT id FROM channels WHERE bot_id=?1 AND id<>?2",
            params![value.bot_id.to_string(), value.id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(db)?;
    if other_binding.is_some() {
        return Err(AppError::Conflict.into());
    }
    match channel(&tx, &value.id) {
        Ok(existing) => {
            // Reply routing snapshots the transport and conversation. Changing
            // either would send old pending replies to a different account.
            if existing.bot_id != value.bot_id
                || existing.transport != value.transport
                || existing.conversation != value.conversation
            {
                return Err(AppError::Conflict.into());
            }
            tx.execute(
                "UPDATE channels SET config=?2,enabled=?3 WHERE id=?1",
                params![value.id, config, value.enabled],
            )
            .map_err(db)?;
        }
        Err(AshError::App(AppError::NotFound)) => {
            tx.execute(
                "INSERT INTO channels(id,bot_id,config,enabled) VALUES(?1,?2,?3,?4)",
                params![value.id, value.bot_id.to_string(), config, value.enabled],
            )
            .map_err(db)?;
        }
        Err(error) => return Err(error),
    }
    if let Some(account) = value.transport.account_id().filter(|_| value.enabled) {
        for other in channels(&tx, None)? {
            if other.id != value.id
                && other.enabled
                && other.transport.account_id().as_ref() == Some(&account)
                && (other.conversation == value.conversation || other.transport != value.transport)
            {
                return Err(AppError::Conflict.into());
            }
        }
    }
    tx.commit().map_err(db)?;
    Ok(())
}

pub(super) fn delete_channel(c: &mut Connection, id: String) -> Result<()> {
    let tx = c.transaction().map_err(db)?;
    let changed = tx
        .execute("DELETE FROM channels WHERE id=?1", [id])
        .map_err(db)?;
    if changed == 0 {
        return Err(AppError::NotFound.into());
    }
    tx.commit().map_err(db)?;
    Ok(())
}

fn channel_origin(config: &ChannelConfiguration, sender: &str) -> InputOrigin {
    InputOrigin::Channel {
        channel_id: config.id.clone(),
        sender: sender.to_owned(),
    }
}

pub(super) fn receive(
    c: &mut Connection,
    channel_id: &str,
    input: ChannelInput,
) -> Result<(Message, bool)> {
    let tx = c.transaction().map_err(db)?;
    let config = channel(&tx, channel_id)?;
    // Deduplication and canonical request validation precede every enabled check.
    if let Some((stored, sender, conversation, reply_context)) = tx
        .query_row(
            "SELECT input_id,sender,conversation,reply_context FROM channel_inputs WHERE channel_id=?1 AND external_id=?2",
            params![channel_id, &input.external_id],
            |row| {
                Ok((
                    id::<MessageId>(row, "input_id")?,
                    row.get::<_, String>("sender")?,
                    row.get::<_, String>("conversation")?,
                    row.get::<_, Option<String>>("reply_context")?,
                ))
            },
        )
        .optional()
        .map_err(db)?
    {
        let message = messages::message(&tx, stored)?;
        if message.session_id != config.bot_id
            || sender != input.sender
            || conversation != input.conversation
            || reply_context != input.reply_context
            || message.input_content() != input.input
        {
            return Err(AppError::Conflict.into());
        }
        return Ok((message, false));
    }
    if !config.enabled {
        return Err(AppError::Busy.into());
    }
    if input.conversation != config.conversation
        || !config.allowed_senders.iter().any(|s| s == &input.sender)
    {
        return Err(AppError::Forbidden.into());
    }
    // A paused Bot still accepts and durably queues a fresh request; only the
    // scheduler decides when dispatch resumes. Channel disablement rejects here.
    let (bot, _) = bot(&tx, config.bot_id)?;
    required(&input.external_id, IDENTITY_BYTES)?;
    required(&input.conversation, IDENTITY_BYTES)?;
    required(&input.sender, SENDER_BYTES)?;
    bounded_optional(&input.reply_context, REPLY_CONTEXT_BYTES)?;
    input.input.validate()?;
    let message = messages::enqueue_in(
        &tx,
        messages::Submission {
            mode: InputMode::Followup,
            // The persisted (channel_id, external_id) mapping above owns replay
            // identity. A deleted binding leaves history but ends that mapping;
            // recreating its public id must never reuse or reroute an old input.
            id: MessageId::new(),
            branch_id: bot.selected_branch_id,
            origin: channel_origin(&config, &input.sender),
            input: input.input,
            reply_to: None,
            created_at: now(),
        },
    )?;
    tx.execute(
        "INSERT INTO channel_inputs(input_id,channel_id,external_id,sender,conversation,reply_context) VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            message.message.id.to_string(),
            channel_id,
            input.external_id,
            input.sender,
            input.conversation,
            input.reply_context
        ],
    )
    .map_err(db)?;
    tx.commit().map_err(db)?;
    Ok((message.message, message.inserted))
}

pub(super) fn input_owner(c: &Connection, input: MessageId) -> Result<SessionId> {
    c.query_row(
        "SELECT c.bot_id FROM channel_inputs i JOIN channels c ON c.id=i.channel_id WHERE i.input_id=?1",
        [input.to_string()],
        |row| id(row, "bot_id"),
    )
    .optional()
    .map_err(db)?
    .ok_or_else(|| AppError::NotFound.into())
}

/// The request must be an accepted channel input owned by this bot. Callers hold
/// the transaction that also creates the child Agent and its task input.
pub(super) fn validate_request_in(
    c: &Connection,
    bot: SessionId,
    request: MessageId,
) -> Result<()> {
    let valid: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM channel_inputs i
             JOIN channels c ON c.id=i.channel_id
             JOIN messages m ON m.id=i.input_id
             WHERE i.input_id=?1 AND c.bot_id=?2
             AND m.role='user' AND m.delivery_kind IN ('claimed','consumed'))",
            params![request.to_string(), bot.to_string()],
            |row| row.get(0),
        )
        .map_err(db)?;
    if !valid {
        return Err(AppError::Forbidden.into());
    }
    Ok(())
}

/// Map the child task input to the original channel input while both identities
/// still exist. The task input's session must be a direct child of the same bot.
pub(super) fn associate_task_in(
    tx: &Transaction<'_>,
    task: MessageId,
    origin: MessageId,
) -> Result<()> {
    if let Some(existing) = tx
        .query_row(
            "SELECT channel_input_id FROM bot_tasks WHERE task_input_id=?1",
            [task.to_string()],
            |row| id::<MessageId>(row, "channel_input_id"),
        )
        .optional()
        .map_err(db)?
    {
        return if existing == origin {
            Ok(())
        } else {
            Err(AppError::Conflict.into())
        };
    }
    let bot = tx
        .query_row(
            "SELECT c.bot_id FROM channel_inputs i JOIN channels c ON c.id=i.channel_id
             WHERE i.input_id=?1",
            [origin.to_string()],
            |row| id::<SessionId>(row, "bot_id"),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::Conflict)?;
    match validate_request_in(tx, bot, origin) {
        Ok(()) => {}
        Err(AshError::App(AppError::Forbidden)) => return Err(AppError::Conflict.into()),
        Err(error) => return Err(error),
    }
    let inserted = tx
        .execute(
            "INSERT INTO bot_tasks(task_input_id,channel_input_id)
             SELECT ?1,?2 WHERE EXISTS(
                SELECT 1 FROM messages task JOIN sessions s ON s.id=task.session_id
                WHERE task.id=?1 AND task.role='user'
                AND s.parent_id=?3 AND s.root_id=?3)",
            params![task.to_string(), origin.to_string(), bot.to_string()],
        )
        .map_err(db)?;
    if inserted != 1 {
        return Err(AppError::Conflict.into());
    }
    Ok(())
}

/// Enqueue a delegated followup and its source association in one transaction.
/// A replay of the same task input keeps the original association.
pub(super) fn send_task_in(
    c: &mut Connection,
    branch_id: BranchId,
    id: MessageId,
    input: Input,
    origin: InputOrigin,
    request: MessageId,
    mode: InputMode,
) -> Result<(Message, bool)> {
    let tx = c.transaction().map_err(db)?;
    let (message, inserted) = super::submit_in(&tx, branch_id, id, input, origin, None, mode)?;
    associate_task_in(&tx, message.id, request)?;
    tx.commit().map_err(db)?;
    Ok((message, inserted))
}

#[cfg(test)]
pub(super) fn associate_task(c: &mut Connection, task: MessageId, origin: MessageId) -> Result<()> {
    let tx = c.transaction().map_err(db)?;
    associate_task_in(&tx, task, origin)?;
    tx.commit().map_err(db)?;
    Ok(())
}

/// Source channel inputs for a report: claimed+consumed inputs of the execution
/// that either map through bot_tasks or are themselves an inbound channel input.
/// Unrelated injected inputs and unmapped task inputs never become reply routes.
pub(super) fn task_sources_in(c: &Connection, execution: MessageId) -> Result<Vec<MessageId>> {
    let sources = query(
        c,
        "SELECT coalesce(t.channel_input_id,m.id) AS source
         FROM messages m LEFT JOIN bot_tasks t ON t.task_input_id=m.id
         WHERE m.delivery_by=?1 AND m.delivery_kind IN ('claimed','consumed')
           AND (t.channel_input_id IS NOT NULL
                OR EXISTS(SELECT 1 FROM channel_inputs i WHERE i.input_id=m.id))
         ORDER BY m.rowid",
        [execution.to_string()],
        |row| id(row, "source"),
    )?;
    let mut seen = std::collections::HashSet::new();
    Ok(sources
        .into_iter()
        .filter(|source| seen.insert(*source))
        .collect())
}

/// QQ limits one inbound request to five group or four c2c messages including
/// acknowledgements. The native worker canonicalizes conversations as
/// `group:<id>` or `c2c:<id>`; anything else is the smaller c2c quota.
fn qq_group(conversation: &str) -> bool {
    conversation.starts_with("group:")
}

pub(super) fn enqueue_reply(
    c: &mut Connection,
    bot: SessionId,
    id: String,
    input_id: MessageId,
    text: String,
) -> Result<ChannelDelivery> {
    required(&id, DELIVERY_ID_BYTES)?;
    required(&text, DELIVERY_TEXT_BYTES)?;
    let tx = c.transaction().map_err(db)?;
    let (owner, channel_id, external_id, conversation, reply_context) = tx
        .query_row(
            "SELECT c.bot_id,i.channel_id,i.external_id,i.conversation,i.reply_context
             FROM channel_inputs i JOIN channels c ON c.id=i.channel_id
             WHERE i.input_id=?1",
            [input_id.to_string()],
            |row| {
                Ok((
                    super::id::<SessionId>(row, "bot_id")?,
                    row.get::<_, String>("channel_id")?,
                    row.get::<_, String>("external_id")?,
                    row.get::<_, String>("conversation")?,
                    row.get::<_, Option<String>>("reply_context")?,
                ))
            },
        )
        .optional()
        .map_err(db)?
        .ok_or(AshError::App(AppError::NotFound))?;
    if owner != bot {
        return Err(AppError::Forbidden.into());
    }
    let acceptance = tx
        .query_row(
            "SELECT role,delivery_kind FROM messages WHERE id=?1",
            [input_id.to_string()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .optional()
        .map_err(db)?
        .ok_or(AshError::App(AppError::NotFound))?;
    if acceptance.0 != "user" || !matches!(acceptance.1.as_deref(), Some("claimed" | "consumed")) {
        return Err(AppError::Conflict.into());
    }
    if let Some(existing) = tx
        .query_row(
            "SELECT * FROM channel_deliveries WHERE id=?1",
            [&id],
            delivery_row,
        )
        .optional()
        .map_err(db)?
    {
        return if existing.channel_id == channel_id
            && existing.input_id == input_id
            && existing.text == text
        {
            Ok(existing)
        } else {
            Err(AppError::Conflict.into())
        };
    }
    let config = channel(&tx, &channel_id)?;
    let sequence: u32 = tx
        .query_row(
            "SELECT coalesce(max(sequence),0)+1 FROM channel_deliveries WHERE input_id=?1",
            [input_id.to_string()],
            |row| row.get::<_, i64>(0),
        )
        .map_err(db)?
        .try_into()
        .map_err(db)?;
    if let ChannelTransport::Qq { .. } = config.transport {
        let limit = if qq_group(&conversation) { 5 } else { 4 };
        if sequence > limit {
            return Err(AppError::Conflict.into());
        }
    }
    let at = now();
    tx.execute(
        "INSERT INTO channel_deliveries(id,channel_id,input_id,external_id,conversation,reply_context,sequence,text,state,attempts,created_at,updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'pending',0,?9,?9)",
        params![
            &id,
            &channel_id,
            input_id.to_string(),
            external_id,
            conversation,
            reply_context,
            sequence,
            text,
            at
        ],
    )
    .map_err(db)?;
    let value = delivery(&tx, &id)?;
    tx.commit().map_err(db)?;
    Ok(value)
}

/// Claim only while both the channel and its bot are enabled. Attempts count
/// claims; Pending is the only state a claim may consume.
pub(super) fn claim_delivery(
    c: &mut Connection,
) -> Result<Option<(ChannelDelivery, ChannelConfiguration)>> {
    let tx = c.transaction().map_err(db)?;
    let Some(id) = tx
        .query_row(
            "SELECT d.id FROM channel_deliveries d
             JOIN channels c ON c.id=d.channel_id
             JOIN bots b ON b.session_id=c.bot_id
             WHERE d.state='pending' AND c.enabled=1 AND b.enabled=1
             AND NOT EXISTS (SELECT 1 FROM channel_deliveries active
                 WHERE active.channel_id=d.channel_id AND active.state='sending')
             ORDER BY d.rowid LIMIT 1",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(db)?
    else {
        return Ok(None);
    };
    let changed = tx
        .execute(
            "UPDATE channel_deliveries SET state='sending',attempts=attempts+1,updated_at=?2
             WHERE id=?1 AND state='pending'",
            params![id, now()],
        )
        .map_err(db)?;
    if changed != 1 {
        return Err(AppError::Conflict.into());
    }
    let value = delivery(&tx, &id)?;
    let config = channel(&tx, &value.channel_id)?;
    tx.commit().map_err(db)?;
    Ok(Some((value, config)))
}

/// Adapters report a definite Sent/Failed or an ambiguous Unknown only from Sending.
pub(super) fn finish_delivery(
    c: &mut Connection,
    id: &str,
    outcome: DeliveryOutcome,
) -> Result<ChannelDelivery> {
    let outcome = outcome.bounded();
    let tx = c.transaction().map_err(db)?;
    let changed = tx
        .execute(
            "UPDATE channel_deliveries SET state=?2,receipt=?3,error=?4,updated_at=?5
             WHERE id=?1 AND state='sending'",
            params![
                id,
                delivery_state(&outcome.state()),
                outcome.receipt(),
                outcome.error(),
                now()
            ],
        )
        .map_err(db)?;
    if changed != 1 {
        return Err(AppError::Conflict.into());
    }
    let value = delivery(&tx, id)?;
    tx.commit().map_err(db)?;
    Ok(value)
}

fn delivery_state(state: &DeliveryState) -> &'static str {
    match state {
        DeliveryState::Pending => "pending",
        DeliveryState::Sending => "sending",
        DeliveryState::Sent => "sent",
        DeliveryState::Failed => "failed",
        DeliveryState::Unknown => "unknown",
    }
}

fn retry_in(c: &mut Connection, id: String, from: &str) -> Result<ChannelDelivery> {
    required(&id, DELIVERY_ID_BYTES)?;
    let tx = c.transaction().map_err(db)?;
    let state = tx
        .query_row(
            "SELECT state FROM channel_deliveries WHERE id=?1",
            [&id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(db)?
        .ok_or(AshError::App(AppError::NotFound))?;
    if state != from {
        return Err(AppError::Conflict.into());
    }
    tx.execute(
        "UPDATE channel_deliveries SET state='pending',receipt=NULL,error=NULL,updated_at=?2
         WHERE id=?1 AND state=?3",
        params![&id, now(), from],
    )
    .map_err(db)?;
    let value = delivery(&tx, &id)?;
    tx.commit().map_err(db)?;
    Ok(value)
}

/// A known rejection may be retried without asking a person.
pub(super) fn retry_delivery(c: &mut Connection, id: String) -> Result<ChannelDelivery> {
    retry_in(c, id, "failed")
}

/// An ambiguous send may only be retried by an explicit user action.
pub(super) fn retry_unknown_delivery(c: &mut Connection, id: String) -> Result<ChannelDelivery> {
    retry_in(c, id, "unknown")
}

pub(super) fn account_cursor(c: &Connection, id: &str) -> Result<Option<String>> {
    required(id, IDENTITY_BYTES)?;
    c.query_row(
        "SELECT cursor FROM channel_cursors WHERE account_id=?1",
        [id],
        |row| row.get(0),
    )
    .optional()
    .map_err(db)
}

/// Compare-and-swap after the adapter admitted an event. `None` means the row
/// must not exist; `Some(previous)` only replaces the observed cursor.
pub(super) fn set_account_cursor(
    c: &mut Connection,
    id: &str,
    expected: Option<String>,
    next: String,
) -> Result<()> {
    required(id, IDENTITY_BYTES)?;
    bounded_optional(&expected, CURSOR_BYTES)?;
    bounded(&next, CURSOR_BYTES)?;
    let tx = c.transaction().map_err(db)?;
    let changed = match expected {
        None => tx
            .execute(
                "INSERT INTO channel_cursors(account_id,cursor) VALUES(?1,?2)
                 ON CONFLICT(account_id) DO NOTHING",
                params![id, next],
            )
            .map_err(db)?,
        Some(previous) => tx
            .execute(
                "UPDATE channel_cursors SET cursor=?3 WHERE account_id=?1 AND cursor=?2",
                params![id, previous, next],
            )
            .map_err(db)?,
    };
    if changed != 1 {
        return Err(AppError::Conflict.into());
    }
    tx.commit().map_err(db)?;
    Ok(())
}

pub(super) fn deliveries(c: &Connection, bot: Option<SessionId>) -> Result<Vec<ChannelDelivery>> {
    query(
        c,
        "SELECT d.* FROM channel_deliveries d JOIN channels c ON c.id=d.channel_id
         WHERE (?1 IS NULL OR c.bot_id=?1) ORDER BY d.rowid DESC LIMIT ?2",
        params![bot.map(|value| value.to_string()), DELIVERY_LIMIT as i64],
        delivery_row,
    )
}

pub(super) fn delivery_page(
    c: &Connection,
    bot: SessionId,
    query: crate::DeliveryQuery,
) -> Result<crate::DeliveryPage> {
    let mut rows = super::query(c,
        "SELECT d.rowid AS position,d.* FROM channel_deliveries d JOIN channels c ON c.id=d.channel_id
         WHERE c.bot_id=?1 AND (?2 IS NULL OR d.rowid<?2) AND (?3 IS NULL OR d.state=?3)
         ORDER BY d.rowid DESC LIMIT ?4",
        params![bot.to_string(), query.before, query.state.as_ref().map(delivery_state), (DELIVERY_LIMIT + 1) as i64],
        |row| Ok((row.get::<_, i64>("position")?, delivery_row(row)?)))?;
    let next = (rows.len() > DELIVERY_LIMIT).then(|| rows[DELIVERY_LIMIT - 1].0.to_string());
    rows.truncate(DELIVERY_LIMIT);
    Ok(crate::DeliveryPage {
        items: rows.into_iter().map(|(_, delivery)| delivery).collect(),
        next,
    })
}

/// Explicit transition used by resume and by scheduler stops/failures. Recovery
/// already presents every bot as paused, so only this call resumes dispatch.
pub(super) fn set_enabled(c: &mut Connection, id: SessionId, enabled: bool) -> Result<()> {
    let tx = c.transaction().map_err(db)?;
    let (_, current) = bot(&tx, id)?;
    if current == enabled {
        return Ok(());
    }
    tx.execute(
        "UPDATE sessions SET revision=revision+1 WHERE id=?1",
        [id.to_string()],
    )
    .map_err(db)?;
    tx.execute(
        "UPDATE bots SET enabled=?2 WHERE session_id=?1",
        params![id.to_string(), enabled],
    )
    .map_err(db)?;
    tx.commit().map_err(db)?;
    Ok(())
}

/// Startup never resends: an interrupted send becomes Unknown. Every bot is
/// explicitly paused so a restart cannot silently resume dispatch. Pending
/// intents remain claimable after an explicit resume; Failed/Unknown keep their
/// explicit retry paths.
pub(super) fn recover(c: &mut Connection, at: &str) -> Result<usize> {
    let tx = c.transaction().map_err(db)?;
    let count = tx
        .execute(
            "UPDATE channel_deliveries SET state='unknown',updated_at=max(updated_at,?1)
             WHERE state='sending'",
            [at],
        )
        .map_err(db)?;
    tx.execute(
        "UPDATE sessions SET revision=revision+1 WHERE id IN (SELECT session_id FROM bots WHERE enabled=1)",
        [],
    )
    .map_err(db)?;
    tx.execute("UPDATE bots SET enabled=0 WHERE enabled=1", [])
        .map_err(db)?;
    tx.commit().map_err(db)?;
    Ok(count)
}

impl Store {
    pub async fn bots(&self) -> Result<Vec<(Session, bool)>> {
        self.call(|c| bots(c)).await
    }
    pub async fn bot(&self, id: SessionId) -> Result<(Session, bool)> {
        self.call(move |c| bot(c, id)).await
    }
    pub async fn bot_enabled(&self, id: SessionId) -> Result<Option<bool>> {
        self.call(move |c| bot_enabled(c, id)).await
    }
    pub async fn bot_creation(&self, id: SessionId) -> Result<Option<CreateBot>> {
        self.call(move |c| bot_creation(c, id)).await
    }
    pub async fn create_bot(
        &self,
        value: Session,
        enabled: bool,
        request: CreateBot,
    ) -> Result<()> {
        self.call(move |c| create_bot(c, value, enabled, request))
            .await
    }
    pub async fn update_bot(&self, value: Session, enabled: bool, expected: u64) -> Result<()> {
        self.call(move |c| update_bot(c, value, enabled, expected))
            .await
    }
    pub async fn set_bot_enabled(&self, id: SessionId, enabled: bool) -> Result<()> {
        self.call(move |c| set_enabled(c, id, enabled)).await
    }
    pub async fn channels(&self, bot: Option<SessionId>) -> Result<Vec<ChannelConfiguration>> {
        self.call(move |c| channels(c, bot)).await
    }
    pub async fn channel(&self, id: String) -> Result<ChannelConfiguration> {
        self.call(move |c| channel(c, &id)).await
    }
    pub async fn save_channel(&self, value: ChannelConfiguration) -> Result<()> {
        self.call(move |c| save_channel(c, value)).await
    }
    pub async fn delete_channel(&self, id: String) -> Result<()> {
        self.call(move |c| delete_channel(c, id)).await
    }
    pub async fn receive_channel(
        &self,
        channel: String,
        input: ChannelInput,
    ) -> Result<(Arc<Message>, bool)> {
        self.call(move |c| {
            Ok({
                let (message, fresh) = receive(c, &channel, input)?;
                (Arc::new(message), fresh)
            })
        })
        .await
    }
    pub async fn channel_input_owner(&self, input: MessageId) -> Result<SessionId> {
        self.call(move |c| input_owner(c, input)).await
    }
    #[cfg(test)]
    pub async fn associate_bot_task(&self, task: MessageId, origin: MessageId) -> Result<()> {
        self.call(move |c| associate_task(c, task, origin)).await
    }
    pub async fn send_bot_task(
        &self,
        branch_id: BranchId,
        id: MessageId,
        input: Input,
        source: MessageRef,
        request: MessageId,
    ) -> Result<(Arc<Message>, bool)> {
        self.call(move |c| {
            let (message, inserted) = send_task_in(
                c,
                branch_id,
                id,
                input,
                InputOrigin::Agent { source },
                request,
                InputMode::Followup,
            )?;
            Ok((Arc::new(message), inserted))
        })
        .await
    }
    #[cfg(test)]
    pub async fn task_sources(&self, execution: MessageId) -> Result<Vec<MessageId>> {
        self.call(move |c| task_sources_in(c, execution)).await
    }
    pub async fn enqueue_reply(
        &self,
        bot: SessionId,
        id: String,
        input_id: MessageId,
        text: String,
    ) -> Result<ChannelDelivery> {
        self.call(move |c| enqueue_reply(c, bot, id, input_id, text))
            .await
    }
    pub async fn claim_delivery(&self) -> Result<Option<(ChannelDelivery, ChannelConfiguration)>> {
        self.call(claim_delivery).await
    }
    pub async fn finish_delivery(
        &self,
        id: String,
        outcome: DeliveryOutcome,
    ) -> Result<ChannelDelivery> {
        self.call(move |c| finish_delivery(c, &id, outcome)).await
    }
    pub async fn retry_delivery(&self, id: String) -> Result<ChannelDelivery> {
        self.call(move |c| retry_delivery(c, id)).await
    }
    pub async fn retry_unknown_delivery(&self, id: String) -> Result<ChannelDelivery> {
        self.call(move |c| retry_unknown_delivery(c, id)).await
    }
    pub async fn delivery_page(
        &self,
        bot: SessionId,
        query: crate::DeliveryQuery,
    ) -> Result<crate::DeliveryPage> {
        self.call(move |c| delivery_page(c, bot, query)).await
    }
    pub async fn list_deliveries(&self, bot: Option<SessionId>) -> Result<Vec<ChannelDelivery>> {
        self.call(move |c| deliveries(c, bot)).await
    }
    pub async fn account_cursor(&self, id: String) -> Result<Option<String>> {
        self.call(move |c| account_cursor(c, &id)).await
    }
    pub async fn set_account_cursor(
        &self,
        id: String,
        expected: Option<String>,
        next: String,
    ) -> Result<()> {
        self.call(move |c| set_account_cursor(c, &id, expected, next))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bots::{BotConfiguration, ChannelReceipt, ChannelTransport};
    use ash_agent::{AgentConfig, Profile};
    use ash_core::{BranchId, Input, ModelId, Part, PartBody, Usage};

    fn creation(session: &Session) -> CreateBot {
        CreateBot {
            id: session.id,
            project_id: session.project_id,
            config: BotConfiguration {
                name: session.name.clone(),
                profile: Profile::builtin("bot").unwrap(),
                model: None,
                enabled: true,
            },
        }
    }

    async fn fixture() -> (tempfile::TempDir, Store, Session, ChannelConfiguration) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let project = store
            .register_project(dir.path().into(), None)
            .await
            .unwrap();
        let id = SessionId::new();
        let at = now();
        let session = Session {
            id,
            project_id: project.id,
            parent_id: None,
            root_id: id,
            selected_branch_id: BranchId::new(),
            name: "bot".into(),
            title: None,
            config: AgentConfig::new(ModelId::new("p/m"), None, None),
            archived: false,
            revision: 0,
            origin: None,
            created_at: at.clone(),
            updated_at: at,
        };
        store
            .create_bot(session.clone(), true, creation(&session))
            .await
            .unwrap();
        let channel = ChannelConfiguration {
            id: "local".into(),
            name: "Local".into(),
            bot_id: id,
            transport: ChannelTransport::Local,
            conversation: "conversation-1".into(),
            allowed_senders: vec!["alice".into()],
            enabled: true,
        };
        store.save_channel(channel.clone()).await.unwrap();
        (dir, store, session, channel)
    }

    async fn create_route_bot(store: &Store, template: &Session) -> Session {
        let id = SessionId::new();
        let session = Session {
            id,
            root_id: id,
            selected_branch_id: BranchId::new(),
            ..template.clone()
        };
        store
            .create_bot(session.clone(), true, creation(&session))
            .await
            .unwrap();
        session
    }

    fn incoming(external: &str, sender: &str, text: &str) -> ChannelInput {
        ChannelInput {
            external_id: external.into(),
            conversation: "conversation-1".into(),
            sender: sender.into(),
            reply_context: None,
            input: Input::user(text),
        }
    }

    fn receipt(message: &Message) -> ChannelReceipt {
        ChannelReceipt {
            message_id: message.id,
            fresh: true,
        }
    }

    #[tokio::test]
    async fn delivery_pages_reach_old_failures_and_preserve_channel_serialization() {
        let (_dir, store, session, channel) = fixture().await;
        let (origin, _) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "reply"))
            .await
            .unwrap();
        store.claim(origin.branch_id).await.unwrap().unwrap();
        for index in 0..205 {
            store
                .enqueue_reply(
                    session.id,
                    format!("reply-{index}"),
                    origin.id,
                    "reply".into(),
                )
                .await
                .unwrap();
        }
        let first = store.claim_delivery().await.unwrap().unwrap().0;
        assert!(
            store.claim_delivery().await.unwrap().is_none(),
            "same channel must wait for its Sending row"
        );
        let other = create_route_bot(&store, &session).await;
        let other_channel = ChannelConfiguration {
            id: "other".into(),
            bot_id: other.id,
            ..channel
        };
        store.save_channel(other_channel.clone()).await.unwrap();
        let (input, _) = store
            .receive_channel(other_channel.id, incoming("e2", "alice", "reply"))
            .await
            .unwrap();
        store.claim(input.branch_id).await.unwrap().unwrap();
        store
            .enqueue_reply(other.id, "other-reply".into(), input.id, "reply".into())
            .await
            .unwrap();
        assert_eq!(
            store.claim_delivery().await.unwrap().unwrap().0.id,
            "other-reply"
        );
        store
            .finish_delivery(first.id.clone(), DeliveryOutcome::unknown("lost response"))
            .await
            .unwrap();
        let page = store
            .delivery_page(session.id, crate::DeliveryQuery::default())
            .await
            .unwrap();
        assert_eq!(page.items.len(), 200);
        let older = store
            .delivery_page(
                session.id,
                crate::DeliveryQuery {
                    before: Some(page.next.unwrap().parse().unwrap()),
                    state: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(older.items.len(), 5);
        assert_eq!(older.items.last().unwrap().id, first.id);
        assert!(older.next.is_none());
        let unresolved = store
            .delivery_page(
                session.id,
                crate::DeliveryQuery {
                    before: None,
                    state: Some(DeliveryState::Unknown),
                },
            )
            .await
            .unwrap();
        assert_eq!(unresolved.items.len(), 1);
        store
            .retry_unknown_delivery(unresolved.items[0].id.clone())
            .await
            .unwrap();
        assert_eq!(
            store.claim_delivery().await.unwrap().unwrap().0.id,
            first.id
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn bots_and_channels_persist_and_validate_ownership() {
        let (dir, store, session, channel) = fixture().await;
        assert_eq!(store.bot(session.id).await.unwrap().0.id, session.id);
        assert_eq!(store.bot_enabled(session.id).await.unwrap(), Some(true));
        assert_eq!(store.channels(None).await.unwrap(), vec![channel.clone()]);
        assert_eq!(
            store.channel("local".into()).await.unwrap(),
            channel.clone()
        );

        let mut saved = channel.clone();
        saved.enabled = false;
        saved.allowed_senders = vec!["bob".into()];
        store.save_channel(saved.clone()).await.unwrap();
        store.close().await.unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        assert_eq!(store.channel("local".into()).await.unwrap(), saved);
        assert_eq!(store.bots().await.unwrap().len(), 1);
        // Recovery pauses every bot explicitly; only an explicit resume dispatches.
        assert_eq!(store.bot_enabled(session.id).await.unwrap(), Some(false));
        store.set_bot_enabled(session.id, true).await.unwrap();
        assert_eq!(store.bot_enabled(session.id).await.unwrap(), Some(true));
        assert!(matches!(
            store.set_bot_enabled(SessionId::new(), true).await,
            Err(AshError::App(AppError::NotFound))
        ));

        let other = Session {
            id: SessionId::new(),
            project_id: session.project_id,
            parent_id: None,
            root_id: session.id,
            selected_branch_id: BranchId::new(),
            name: "nested".into(),
            title: None,
            config: session.config.clone(),
            archived: false,
            revision: 0,
            origin: None,
            created_at: now(),
            updated_at: now(),
        };
        assert!(matches!(
            store
                .create_bot(other.clone(), true, creation(&other))
                .await,
            Err(AshError::App(AppError::Conflict))
        ));

        let mut missing = channel.clone();
        missing.id = "missing".into();
        missing.bot_id = SessionId::new();
        assert!(matches!(
            store.save_channel(missing).await,
            Err(AshError::App(AppError::NotFound))
        ));
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn create_bot_persists_its_title_and_replays_idempotently() {
        let (_dir, store, parent, _) = fixture().await;
        let id = SessionId::new();
        let at = now();
        let bot = Session {
            id,
            project_id: parent.project_id,
            parent_id: None,
            root_id: id,
            selected_branch_id: BranchId::new(),
            name: "titled".into(),
            title: Some("Coordinator UI".into()),
            config: parent.config.clone(),
            archived: false,
            revision: 0,
            origin: None,
            created_at: at.clone(),
            updated_at: at,
        };
        store
            .create_bot(bot.clone(), true, creation(&bot))
            .await
            .unwrap();
        assert_eq!(
            store.bot(id).await.unwrap().0.title.as_deref(),
            Some("Coordinator UI")
        );
        store
            .create_bot(bot.clone(), true, creation(&bot))
            .await
            .unwrap();
        assert_eq!(
            store.bot(id).await.unwrap().0.title.as_deref(),
            Some("Coordinator UI")
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn create_replay_compares_original_request_without_restoring_runtime_state() {
        let (dir, store, session, _) = fixture().await;
        let request = creation(&session);
        assert_eq!(
            store.bot_creation(session.id).await.unwrap(),
            Some(request.clone())
        );
        assert_eq!(store.bot_creation(SessionId::new()).await.unwrap(), None);
        let mut updated = session.clone();
        updated.title = Some("Updated bot".into());
        updated.config = AgentConfig::new(ModelId::new("p/updated"), None, None);
        store
            .update_bot(updated, false, session.revision)
            .await
            .unwrap();
        let current = store.bot(session.id).await.unwrap();
        let mut re_resolved = session.clone();
        re_resolved.config = AgentConfig::new(ModelId::new("p/new-default"), None, None);
        store
            .create_bot(re_resolved, true, request.clone())
            .await
            .unwrap();
        let replayed = store.bot(session.id).await.unwrap();
        assert_eq!(replayed.0.config, current.0.config);
        assert_eq!(replayed.0.title, current.0.title);
        assert_eq!(replayed.0.revision, current.0.revision);
        assert!(!replayed.1);
        let mut explicit_model = request.clone();
        explicit_model.config.model = Some("p/m".into());
        assert!(matches!(
            store
                .create_bot(session.clone(), true, explicit_model)
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        let mut different_enabled = request.clone();
        different_enabled.config.enabled = false;
        assert!(matches!(
            store
                .create_bot(session.clone(), false, different_enabled)
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        store.close().await.unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        assert_eq!(store.bot_creation(session.id).await.unwrap(), Some(request));
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn enablement_changes_invalidate_stale_updates_but_noops_keep_revision() {
        let (dir, store, session, _) = fixture().await;
        store.set_bot_enabled(session.id, true).await.unwrap();
        assert_eq!(
            store.session(session.id).await.unwrap().revision,
            session.revision
        );
        store.set_bot_enabled(session.id, false).await.unwrap();
        let stopped = store.session(session.id).await.unwrap();
        assert_eq!(stopped.revision, session.revision + 1);
        store.set_bot_enabled(session.id, false).await.unwrap();
        assert_eq!(
            store.session(session.id).await.unwrap().revision,
            stopped.revision
        );
        assert!(matches!(
            store
                .update_bot(session.clone(), true, session.revision)
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        assert_eq!(store.bot_enabled(session.id).await.unwrap(), Some(false));
        store.set_bot_enabled(session.id, true).await.unwrap();
        let resumed = store.session(session.id).await.unwrap();
        assert_eq!(resumed.revision, stopped.revision + 1);
        store.close().await.unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let recovered = store.session(session.id).await.unwrap();
        assert_eq!(recovered.revision, resumed.revision + 1);
        assert!(matches!(
            store
                .update_bot(resumed.clone(), true, resumed.revision)
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        store.close().await.unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        assert_eq!(
            store.session(session.id).await.unwrap().revision,
            recovered.revision
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_bot_has_one_channel_even_when_either_binding_is_disabled() {
        let (_dir, store, session, original) = fixture().await;
        for original_enabled in [true, false] {
            let mut current = original.clone();
            current.enabled = original_enabled;
            store.save_channel(current.clone()).await.unwrap();
            for candidate_enabled in [true, false] {
                let mut candidate = current.clone();
                candidate.id = "second-channel".into();
                candidate.conversation = "other-conversation".into();
                candidate.enabled = candidate_enabled;
                assert!(matches!(
                    store.save_channel(candidate).await,
                    Err(AshError::App(AppError::Conflict))
                ));
                assert_eq!(
                    store.channels(Some(session.id)).await.unwrap(),
                    vec![current.clone()]
                );
            }
            current.name = "Renamed".into();
            store.save_channel(current.clone()).await.unwrap();
            assert_eq!(store.channel(current.id.clone()).await.unwrap(), current);
        }
        store.delete_channel(original.id.clone()).await.unwrap();
        let mut replacement = original;
        replacement.id = "replacement".into();
        replacement.conversation = "replacement-conversation".into();
        store.save_channel(replacement.clone()).await.unwrap();
        assert_eq!(
            store.channels(Some(session.id)).await.unwrap(),
            vec![replacement]
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn update_bot_persists_config_and_enablement_under_revision() {
        let (_dir, store, mut session, channel) = fixture().await;
        let (first, fresh) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "hello"))
            .await
            .unwrap();
        assert!(fresh);
        session.title = Some("Coordinator".into());
        session.config = AgentConfig::new(ModelId::new("p/other"), None, Some("system".into()));
        let revision = store.session(session.id).await.unwrap().revision;
        store
            .update_bot(session.clone(), false, revision)
            .await
            .unwrap();
        let (updated, enabled) = store.bot(session.id).await.unwrap();
        assert!(!enabled);
        assert_eq!(updated.title.as_deref(), Some("Coordinator"));
        assert_eq!(updated.config.model, ModelId::new("p/other"));
        assert_eq!(updated.revision, revision + 1);
        assert!(matches!(
            store.update_bot(session.clone(), true, revision).await,
            Err(AshError::App(AppError::Conflict))
        ));
        // A paused bot still persists fresh input; dispatch waits for explicit resume.
        let (queued, fresh) = store
            .receive_channel(channel.id.clone(), incoming("e2", "alice", "queued"))
            .await
            .unwrap();
        assert!(fresh);
        assert_eq!(queued.session_id, session.id);

        // A duplicate still validates the canonical request while the bot is paused.
        let (message, fresh) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "hello"))
            .await
            .unwrap();
        assert!(!fresh);
        assert_eq!(message.id, first.id);
        assert_eq!(message.id, receipt(&message).message_id);
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn receive_validates_auth_but_duplicates_survive_disablement() {
        let (_dir, store, session, channel) = fixture().await;
        let (first, fresh) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "hello"))
            .await
            .unwrap();
        assert!(fresh);
        assert_eq!(first.session_id, session.id);
        assert_eq!(
            store.channel_input_owner(first.id).await.unwrap(),
            session.id
        );

        let mut disabled = channel.clone();
        disabled.enabled = false;
        store.save_channel(disabled.clone()).await.unwrap();
        let (replay, fresh) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "hello"))
            .await
            .unwrap();
        assert!(!fresh);
        assert_eq!(replay.id, first.id);
        assert_eq!(replay.branch_id, first.branch_id);
        assert!(matches!(
            store
                .receive_channel(channel.id.clone(), incoming("e1", "alice", "changed"))
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        assert!(matches!(
            store
                .receive_channel(channel.id.clone(), incoming("e2", "alice", "new"))
                .await,
            Err(AshError::App(AppError::Busy))
        ));

        disabled.enabled = true;
        disabled.allowed_senders = vec!["bob".into()];
        store.save_channel(disabled).await.unwrap();
        assert!(matches!(
            store
                .receive_channel(channel.id.clone(), incoming("e3", "alice", "wrong sender"))
                .await,
            Err(AshError::App(AppError::Forbidden))
        ));
        let mut wrong_conversation = incoming("e4", "bob", "wrong conversation");
        wrong_conversation.conversation = "conversation-2".into();
        assert!(matches!(
            store
                .receive_channel(channel.id.clone(), wrong_conversation)
                .await,
            Err(AshError::App(AppError::Forbidden))
        ));
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn recreating_a_channel_for_the_same_bot_never_redirects_old_requests() {
        let (_dir, store, session, mut channel) = fixture().await;
        let (old, _) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "hello"))
            .await
            .unwrap();
        let (_, execution) = store.claim(old.branch_id).await.unwrap().unwrap();
        store
            .finish(
                execution.id,
                ash_core::MessageResult::Yielded,
                Usage::default(),
            )
            .await
            .unwrap();
        let old = store.message(old.id).await.unwrap();
        store.delete_channel(channel.id.clone()).await.unwrap();
        channel.conversation = "new-conversation".into();
        store.save_channel(channel.clone()).await.unwrap();
        let mut input = incoming("e1", "alice", "hello");
        input.conversation = channel.conversation.clone();
        input.reply_context = Some("new-reply-context".into());
        let (new, fresh) = store
            .receive_channel(channel.id.clone(), input.clone())
            .await
            .unwrap();
        assert!(fresh);
        assert_ne!(new.id, old.id);
        assert!(new.is_pending());
        assert_eq!(store.message(old.id).await.unwrap().state, old.state);
        assert!(matches!(
            store
                .enqueue_reply(session.id, "late-reply".into(), old.id, "old answer".into())
                .await,
            Err(AshError::App(AppError::NotFound))
        ));
        let (replay, fresh) = store.receive_channel(channel.id, input).await.unwrap();
        assert!(!fresh);
        assert_eq!(replay.id, new.id);
        store.claim(new.branch_id).await.unwrap().unwrap();
        let reply = store
            .enqueue_reply(session.id, "new-reply".into(), new.id, "new answer".into())
            .await
            .unwrap();
        assert_eq!(reply.conversation, channel.conversation);
        assert_eq!(reply.reply_context.as_deref(), Some("new-reply-context"));
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn recreating_a_channel_for_another_bot_accepts_a_fresh_request() {
        let (_dir, store, session, mut channel) = fixture().await;
        let (old, _) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "hello"))
            .await
            .unwrap();
        store.delete_channel(channel.id.clone()).await.unwrap();
        let other = create_route_bot(&store, &session).await;
        channel.bot_id = other.id;
        store.save_channel(channel.clone()).await.unwrap();
        let (new, fresh) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "hello"))
            .await
            .unwrap();
        assert!(fresh);
        assert_ne!(new.id, old.id);
        assert_eq!(new.session_id, other.id);
        assert_eq!(store.channel_input_owner(new.id).await.unwrap(), other.id);
        assert!(matches!(
            store.channel_input_owner(old.id).await,
            Err(AshError::App(AppError::NotFound))
        ));
        assert_eq!(store.message(old.id).await.unwrap().session_id, session.id);
        assert_eq!(
            store.pending(other.selected_branch_id).await.unwrap().len(),
            1
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn failed_channel_receipts_roll_back_and_committed_replays_survive_restart() {
        let (dir, store, session, channel) = fixture().await;
        store
            .call(|c| {
                c.execute_batch(
                    "CREATE TEMP TRIGGER reject_receipt BEFORE INSERT ON channel_inputs
                     BEGIN SELECT RAISE(ABORT, 'receipt unavailable'); END;",
                )
                .map_err(db)
            })
            .await
            .unwrap();
        assert!(store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "hello"))
            .await
            .is_err());
        assert!(store
            .pending(session.selected_branch_id)
            .await
            .unwrap()
            .is_empty());
        store
            .call(|c| c.execute_batch("DROP TRIGGER reject_receipt;").map_err(db))
            .await
            .unwrap();
        let (first, fresh) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "hello"))
            .await
            .unwrap();
        assert!(fresh);
        store.close().await.unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let (replay, fresh) = store
            .receive_channel(channel.id, incoming("e1", "alice", "hello"))
            .await
            .unwrap();
        assert!(!fresh);
        assert_eq!(replay.id, first.id);
        assert_eq!(
            store
                .pending(session.selected_branch_id)
                .await
                .unwrap()
                .len(),
            1
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn task_association_requires_a_child_of_the_same_bot() {
        let (_dir, store, session, channel) = fixture().await;
        let (origin, _) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "delegate"))
            .await
            .unwrap();
        // The bot must have accepted the request before it can be delegated.
        let (_, execution) = store.claim(origin.branch_id).await.unwrap().unwrap();
        let child = Session {
            id: SessionId::new(),
            project_id: session.project_id,
            parent_id: Some(session.id),
            root_id: session.id,
            selected_branch_id: BranchId::new(),
            name: "child".into(),
            title: None,
            config: session.config.clone(),
            archived: false,
            revision: 0,
            origin: None,
            created_at: now(),
            updated_at: now(),
        };
        store.create_session(child.clone()).await.unwrap();
        let task_id = MessageId::new();
        let source = execution.reference(None);
        let (task, fresh) = store
            .send_bot_task(
                child.selected_branch_id,
                task_id,
                Input::user("do work"),
                source.clone(),
                origin.id,
            )
            .await
            .unwrap();
        assert!(fresh);
        let (replayed, fresh) = store
            .send_bot_task(
                child.selected_branch_id,
                task_id,
                Input::user("do work"),
                source,
                origin.id,
            )
            .await
            .unwrap();
        assert!(!fresh);
        assert_eq!(replayed.id, task.id);
        store.associate_bot_task(task.id, origin.id).await.unwrap();
        let (child_input, child_execution) = store
            .claim(child.selected_branch_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(child_input.id, task.id);
        let injected = MessageId::new();
        store
            .send_mode(
                child.selected_branch_id,
                injected,
                Input::user("unrelated"),
                None,
                None,
                InputMode::Inject,
            )
            .await
            .unwrap();
        let received = Part::new(PartBody::Received {
            input_ids: vec![injected],
        });
        let received_id = received.id;
        store
            .confirm(
                child_execution.id,
                vec![received],
                Usage::default(),
                vec![(injected, received_id)],
            )
            .await
            .unwrap();
        // A consumed Inject is not a stable channel route and must not leak.
        assert_eq!(
            store.task_sources(child_execution.id).await.unwrap(),
            vec![origin.id]
        );
        assert_eq!(
            store.task_sources(execution.id).await.unwrap(),
            vec![origin.id]
        );

        let (foreign, _) = store
            .receive_channel(channel.id.clone(), incoming("e2", "alice", "other"))
            .await
            .unwrap();
        assert!(matches!(
            store.associate_bot_task(task.id, foreign.id).await,
            Err(AshError::App(AppError::Conflict))
        ));
        assert!(matches!(
            store.associate_bot_task(origin.id, origin.id).await,
            Err(AshError::App(AppError::Conflict))
        ));
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn bot_completion_report_is_a_followup_with_the_original_request_route() {
        let (_dir, store, session, channel) = fixture().await;
        let (origin, _) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "delegate"))
            .await
            .unwrap();
        let (_, bot_execution) = store.claim(origin.branch_id).await.unwrap().unwrap();
        let child = Session {
            id: SessionId::new(),
            project_id: session.project_id,
            parent_id: Some(session.id),
            root_id: session.id,
            selected_branch_id: BranchId::new(),
            name: "child".into(),
            title: None,
            config: session.config.clone(),
            archived: false,
            revision: 0,
            origin: None,
            created_at: now(),
            updated_at: now(),
        };
        store.create_session(child.clone()).await.unwrap();
        store
            .send_bot_task(
                child.selected_branch_id,
                MessageId::new(),
                Input::user("do work"),
                bot_execution.reference(None),
                origin.id,
            )
            .await
            .unwrap();
        let (_, child_execution) = store
            .claim(child.selected_branch_id)
            .await
            .unwrap()
            .unwrap();
        store
            .finish(
                child_execution.id,
                ash_core::MessageResult::Yielded,
                Usage::default(),
            )
            .await
            .unwrap();
        let report = store
            .pending(session.selected_branch_id)
            .await
            .unwrap()
            .into_iter()
            .find(|message| matches!(message.origin(), Some(InputOrigin::AgentFinished { .. })))
            .unwrap();
        assert_eq!(report.input_mode(), Some(InputMode::Followup));
        let text = report.input_content().text();
        assert!(
            text.contains(&format!("request_ids=\"{}\"", origin.id)),
            "{text}"
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn replies_require_an_accepted_input_owned_by_the_bot() {
        let (_dir, store, session, channel) = fixture().await;
        let (origin, _) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "reply"))
            .await
            .unwrap();
        assert!(matches!(
            store
                .enqueue_reply(session.id, "tool-part".into(), origin.id, "early".into())
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        store.claim(origin.branch_id).await.unwrap().unwrap();
        assert!(matches!(
            store
                .enqueue_reply(
                    SessionId::new(),
                    "tool-part".into(),
                    origin.id,
                    "foreign".into()
                )
                .await,
            Err(AshError::App(AppError::Forbidden))
        ));
        let delivery = store
            .enqueue_reply(session.id, "tool-part".into(), origin.id, "done".into())
            .await
            .unwrap();
        assert_eq!(delivery.state, DeliveryState::Pending);
        assert_eq!(delivery.attempts, 0);
        assert_eq!(delivery.sequence, 1);
        assert_eq!(delivery.external_id, "e1");
        let replay = store
            .enqueue_reply(session.id, "tool-part".into(), origin.id, "done".into())
            .await
            .unwrap();
        assert_eq!(replay.id, delivery.id);
        assert_eq!(replay.sequence, 1);
        assert!(matches!(
            store
                .enqueue_reply(session.id, "tool-part".into(), origin.id, "changed".into())
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn delivery_state_machine_and_recovery_never_retry_blindly() {
        let (dir, store, session, channel) = fixture().await;
        let (origin, _) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "reply"))
            .await
            .unwrap();
        store.claim(origin.branch_id).await.unwrap().unwrap();
        let first = store
            .enqueue_reply(session.id, "part-1".into(), origin.id, "one".into())
            .await
            .unwrap();
        let (claimed, config) = store.claim_delivery().await.unwrap().unwrap();
        assert_eq!(claimed.id, first.id);
        assert_eq!(claimed.sequence, 1);
        assert_eq!(claimed.state, DeliveryState::Sending);
        assert_eq!(claimed.attempts, 1);
        assert_eq!(config, channel);
        assert!(store.claim_delivery().await.unwrap().is_none());
        let sent = store
            .finish_delivery(first.id.clone(), DeliveryOutcome::sent("remote-1"))
            .await
            .unwrap();
        assert_eq!(sent.state, DeliveryState::Sent);
        assert!(matches!(
            store
                .finish_delivery(first.id.clone(), DeliveryOutcome::sent("remote-1"),)
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        assert!(matches!(
            store.retry_delivery(first.id.clone()).await,
            Err(AshError::App(AppError::Conflict))
        ));

        let second = store
            .enqueue_reply(session.id, "part-2".into(), origin.id, "two".into())
            .await
            .unwrap();
        assert_eq!(second.sequence, 2);
        store.claim_delivery().await.unwrap().unwrap();
        store.close().await.unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        assert_eq!(store.bot_enabled(session.id).await.unwrap(), Some(false));
        store.set_bot_enabled(session.id, true).await.unwrap();
        let interrupted = store
            .list_deliveries(Some(session.id))
            .await
            .unwrap()
            .into_iter()
            .find(|delivery| delivery.id == second.id)
            .unwrap();
        assert_eq!(interrupted.state, DeliveryState::Unknown);
        assert!(matches!(
            store.retry_delivery(second.id.clone()).await,
            Err(AshError::App(AppError::Conflict))
        ));
        let retried = store
            .retry_unknown_delivery(second.id.clone())
            .await
            .unwrap();
        assert_eq!(retried.state, DeliveryState::Pending);
        let (claimed, _) = store.claim_delivery().await.unwrap().unwrap();
        assert_eq!(claimed.attempts, 2);
        store
            .finish_delivery(second.id.clone(), DeliveryOutcome::failed("rejected"))
            .await
            .unwrap();
        let retried = store.retry_delivery(second.id.clone()).await.unwrap();
        assert_eq!(retried.state, DeliveryState::Pending);
        assert!(retried.error.is_none());
        assert!(matches!(
            store
                .finish_delivery(second.id.clone(), DeliveryOutcome::failed("too late"),)
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn delivery_outcomes_are_utf8_bounded_before_terminal_storage() {
        let (_dir, store, session, channel) = fixture().await;
        let (origin, _) = store
            .receive_channel(channel.id, incoming("e1", "alice", "reply"))
            .await
            .unwrap();
        store.claim(origin.branch_id).await.unwrap().unwrap();
        for (index, outcome) in [
            DeliveryOutcome::Sent {
                receipt: "界".repeat(4096),
            },
            DeliveryOutcome::Failed {
                error: "界".repeat(4096),
            },
            DeliveryOutcome::Unknown {
                error: "界".repeat(4096),
            },
        ]
        .into_iter()
        .enumerate()
        {
            let intent = store
                .enqueue_reply(
                    session.id,
                    format!("part-{index}"),
                    origin.id,
                    "reply".into(),
                )
                .await
                .unwrap();
            let (claimed, _) = store.claim_delivery().await.unwrap().unwrap();
            assert_eq!(claimed.id, intent.id);
            let expected = outcome.state();
            let finished = store
                .finish_delivery(intent.id.clone(), outcome)
                .await
                .unwrap();
            assert_eq!(finished.state, expected);
            let detail = finished.receipt.or(finished.error).unwrap();
            assert_eq!(detail.len(), 8190);
            assert!(matches!(
                store
                    .finish_delivery(intent.id, DeliveryOutcome::sent("late"))
                    .await,
                Err(AshError::App(AppError::Conflict))
            ));
        }
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn disabled_bot_keeps_pending_deliveries_unclaimable() {
        let (_dir, store, session, channel) = fixture().await;
        let (origin, _) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "reply"))
            .await
            .unwrap();
        store.claim(origin.branch_id).await.unwrap().unwrap();
        let pending = store
            .enqueue_reply(session.id, "part-1".into(), origin.id, "one".into())
            .await
            .unwrap();
        let revision = store.session(session.id).await.unwrap().revision;
        store
            .update_bot(session.clone(), false, revision)
            .await
            .unwrap();
        assert!(store.claim_delivery().await.unwrap().is_none());
        assert_eq!(
            store
                .list_deliveries(Some(session.id))
                .await
                .unwrap()
                .into_iter()
                .find(|delivery| delivery.id == pending.id)
                .unwrap()
                .state,
            DeliveryState::Pending
        );
        store.update_bot(session, true, revision + 1).await.unwrap();
        assert_eq!(
            store.claim_delivery().await.unwrap().unwrap().0.id,
            pending.id
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn schema_nineteen_is_rejected_before_recovery_can_mutate_it() {
        let dir = tempfile::tempdir().unwrap();
        let database = rusqlite::Connection::open(dir.path().join("ash.sqlite3")).unwrap();
        database
            .execute_batch("CREATE TABLE sessions(id TEXT PRIMARY KEY); PRAGMA user_version=19;")
            .unwrap();
        drop(database);
        let error = Store::open(dir.path()).await.err().unwrap().to_string();
        assert!(error.contains("schema version 19"), "{error}");
        assert!(error.contains("expected 21"), "{error}");
        assert!(error.contains("migrate-schema21.py"), "{error}");
        let database = rusqlite::Connection::open(dir.path().join("ash.sqlite3")).unwrap();
        assert_eq!(
            database
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            19
        );
        assert_eq!(
            database
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE name IN ('bots','channel_deliveries')",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn account_cursor_is_compare_and_swap_and_survives_route_deletion() {
        let (dir, store, _session, channel) = fixture().await;
        let account = "weixin:account-1".to_owned();
        assert_eq!(store.account_cursor(account.clone()).await.unwrap(), None);
        store
            .set_account_cursor(account.clone(), None, "cursor-1".into())
            .await
            .unwrap();
        assert_eq!(
            store.account_cursor(account.clone()).await.unwrap(),
            Some("cursor-1".into())
        );
        assert!(matches!(
            store
                .set_account_cursor(account.clone(), None, "cursor-2".into())
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        store
            .set_account_cursor(account.clone(), Some("cursor-1".into()), "cursor-2".into())
            .await
            .unwrap();
        assert!(matches!(
            store
                .set_account_cursor(account.clone(), Some("cursor-1".into()), "cursor-3".into())
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        store.delete_channel(channel.id).await.unwrap();
        store.close().await.unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        assert_eq!(
            store.account_cursor(account).await.unwrap(),
            Some("cursor-2".into())
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn account_cursor_rejects_oversized_identifiers_and_values() {
        let (_dir, store, _, _) = fixture().await;
        assert!(matches!(
            store.account_cursor("a".repeat(IDENTITY_BYTES + 1)).await,
            Err(AshError::App(AppError::PayloadTooLarge))
        ));
        assert!(matches!(
            store
                .set_account_cursor("a".repeat(IDENTITY_BYTES + 1), None, "next".into())
                .await,
            Err(AshError::App(AppError::PayloadTooLarge))
        ));
        assert!(matches!(
            store
                .set_account_cursor("weixin:one".into(), None, "x".repeat(CURSOR_BYTES + 1))
                .await,
            Err(AshError::App(AppError::PayloadTooLarge))
        ));
        assert!(matches!(
            store
                .set_account_cursor(
                    "weixin:one".into(),
                    Some("x".repeat(CURSOR_BYTES + 1)),
                    "next".into()
                )
                .await,
            Err(AshError::App(AppError::PayloadTooLarge))
        ));
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn channel_identity_and_active_native_accounts_are_immutable() {
        let (_dir, store, session, channel) = fixture().await;
        let mut transport_changed = channel.clone();
        transport_changed.transport = ChannelTransport::Feishu {
            app_id: "app".into(),
            app_secret_env: "SECRET".into(),
            verification_token_env: "TOKEN".into(),
            bot_open_id: "open".into(),
        };
        assert!(matches!(
            store.save_channel(transport_changed).await,
            Err(AshError::App(AppError::Conflict))
        ));
        let mut conversation_changed = channel.clone();
        conversation_changed.conversation = "conversation-2".into();
        assert!(matches!(
            store.save_channel(conversation_changed).await,
            Err(AshError::App(AppError::Conflict))
        ));

        let mut qq = channel.clone();
        qq.id = "qq-1".into();
        qq.bot_id = create_route_bot(&store, &session).await.id;
        qq.transport = ChannelTransport::Qq {
            app_id: "qq-app".into(),
            app_secret_env: "QQ_SECRET".into(),
        };
        qq.conversation = "group:g1".into();
        store.save_channel(qq.clone()).await.unwrap();
        let mut duplicate = qq.clone();
        duplicate.id = "qq-2".into();
        duplicate.bot_id = create_route_bot(&store, &session).await.id;
        assert!(matches!(
            store.save_channel(duplicate.clone()).await,
            Err(AshError::App(AppError::Conflict))
        ));
        duplicate.enabled = false;
        store.save_channel(duplicate).await.unwrap();
        let mut second_route = qq.clone();
        second_route.id = "qq-second-conversation".into();
        second_route.bot_id = create_route_bot(&store, &session).await.id;
        second_route.conversation = "group:g2".into();
        store.save_channel(second_route.clone()).await.unwrap();
        let mut credentials_changed = second_route;
        credentials_changed.id = "qq-other-credentials".into();
        credentials_changed.bot_id = create_route_bot(&store, &session).await.id;
        credentials_changed.conversation = "group:g3".into();
        credentials_changed.transport = ChannelTransport::Qq {
            app_id: "qq-app".into(),
            app_secret_env: "OTHER_QQ_SECRET".into(),
        };
        assert!(matches!(
            store.save_channel(credentials_changed).await,
            Err(AshError::App(AppError::Conflict))
        ));

        let mut weixin = channel.clone();
        weixin.id = "weixin-1".into();
        weixin.bot_id = create_route_bot(&store, &session).await.id;
        weixin.transport = ChannelTransport::Weixin {
            bot_token_env: "WEIXIN_TOKEN".into(),
            bot_id: "account-1".into(),
        };
        store.save_channel(weixin.clone()).await.unwrap();
        let mut shared = weixin.clone();
        shared.id = "weixin-shared".into();
        shared.bot_id = create_route_bot(&store, &session).await.id;
        shared.conversation = "conversation-2".into();
        store.save_channel(shared).await.unwrap();
        let mut forged = weixin.clone();
        forged.id = "weixin-2".into();
        forged.bot_id = create_route_bot(&store, &session).await.id;
        forged.conversation = "conversation-3".into();
        forged.transport = ChannelTransport::Weixin {
            bot_token_env: "OTHER_WEIXIN_TOKEN".into(),
            bot_id: "account-1".into(),
        };
        assert!(matches!(
            store.save_channel(forged).await,
            Err(AshError::App(AppError::Conflict))
        ));
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn reply_context_is_part_of_the_immutable_input_fingerprint() {
        let (_dir, store, session, channel) = fixture().await;
        let mut input = incoming("e1", "alice", "hello");
        input.reply_context = Some("thread-1".into());
        let (origin, fresh) = store
            .receive_channel(channel.id.clone(), input.clone())
            .await
            .unwrap();
        assert!(fresh);
        let (replay, fresh) = store
            .receive_channel(channel.id.clone(), input.clone())
            .await
            .unwrap();
        assert!(!fresh);
        assert_eq!(replay.id, origin.id);
        let mut changed = input;
        changed.reply_context = Some("thread-2".into());
        assert!(matches!(
            store.receive_channel(channel.id.clone(), changed).await,
            Err(AshError::App(AppError::Conflict))
        ));
        store.claim(origin.branch_id).await.unwrap().unwrap();
        let delivery = store
            .enqueue_reply(session.id, "part-1".into(), origin.id, "done".into())
            .await
            .unwrap();
        assert_eq!(delivery.reply_context.as_deref(), Some("thread-1"));
        assert_eq!(delivery.sequence, 1);
        let (claimed, _) = store.claim_delivery().await.unwrap().unwrap();
        assert_eq!(claimed.reply_context.as_deref(), Some("thread-1"));
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn qq_sequence_increments_per_input_and_enforces_the_c2c_quota() {
        let (_dir, store, template, channel) = fixture().await;
        let session = create_route_bot(&store, &template).await;
        let mut qq = channel.clone();
        qq.id = "qq".into();
        qq.bot_id = session.id;
        qq.transport = ChannelTransport::Qq {
            app_id: "qq-app".into(),
            app_secret_env: "QQ_SECRET".into(),
        };
        qq.conversation = "c2c:user-openid".into();
        store.save_channel(qq.clone()).await.unwrap();
        let mut inbound = incoming("q1", "alice", "hello");
        inbound.conversation = "c2c:user-openid".into();
        let (origin, _) = store.receive_channel(qq.id.clone(), inbound).await.unwrap();
        store.claim(origin.branch_id).await.unwrap().unwrap();
        for expected in 1..=4 {
            let delivery = store
                .enqueue_reply(
                    session.id,
                    format!("part-{expected}"),
                    origin.id,
                    format!("message {expected}"),
                )
                .await
                .unwrap();
            assert_eq!(delivery.sequence, expected);
        }
        assert!(matches!(
            store
                .enqueue_reply(session.id, "part-5".into(), origin.id, "message 5".into())
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        // A stable id replay keeps its allocated sequence and does not consume quota.
        let replay = store
            .enqueue_reply(session.id, "part-1".into(), origin.id, "message 1".into())
            .await
            .unwrap();
        assert_eq!(replay.sequence, 1);
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn recovery_pauses_bots_and_keeps_pending_deliveries_claimable() {
        let (dir, store, session, channel) = fixture().await;
        let (origin, _) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "reply"))
            .await
            .unwrap();
        store.claim(origin.branch_id).await.unwrap().unwrap();
        let pending = store
            .enqueue_reply(session.id, "part-1".into(), origin.id, "one".into())
            .await
            .unwrap();
        store.close().await.unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        assert_eq!(store.bot_enabled(session.id).await.unwrap(), Some(false));
        assert!(store.claim_delivery().await.unwrap().is_none());
        assert_eq!(
            store
                .list_deliveries(Some(session.id))
                .await
                .unwrap()
                .into_iter()
                .find(|delivery| delivery.id == pending.id)
                .unwrap()
                .state,
            DeliveryState::Pending
        );
        store.set_bot_enabled(session.id, true).await.unwrap();
        assert_eq!(
            store.claim_delivery().await.unwrap().unwrap().0.id,
            pending.id
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn older_schemas_are_rejected_without_opening_or_mutation() {
        for version in [17, 18] {
            let dir = tempfile::tempdir().unwrap();
            let database = rusqlite::Connection::open(dir.path().join("ash.sqlite3")).unwrap();
            database
                .execute_batch(&format!(
                    "CREATE TABLE sessions(id TEXT PRIMARY KEY); PRAGMA user_version={version};"
                ))
                .unwrap();
            drop(database);
            let error = Store::open(dir.path()).await.err().unwrap().to_string();
            assert!(error.contains("expected 21"), "{error}");
            assert!(error.contains("migrate-schema21.py"), "{error}");
            let database = rusqlite::Connection::open(dir.path().join("ash.sqlite3")).unwrap();
            assert_eq!(
                database
                    .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                version
            );
            assert_eq!(
                database
                    .query_row(
                        "SELECT count(*) FROM sqlite_master WHERE name IN ('bots','channel_deliveries')",
                        [],
                        |row| row.get::<_, i64>(0)
                    )
                    .unwrap(),
                0
            );
        }
    }
}
