//! Bot roots, channel bindings, inbound deduplication and outbound delivery intents.
//! A Bot is its existing root Session; this module adds no second Agent lifecycle.
use super::{
    db, decode, encode, get_session, id, now, query, session, transactions, Result, Store,
};
use crate::bots::{
    BotAutoAccount, ChannelConfiguration, ChannelDelivery, ChannelInput, ChannelTransport,
    CreateBot, DeliveryOutcome, DeliveryState,
};
use crate::Session;
use ash_core::{
    AppError, AshError, InputMode, Item, ItemBody, ItemId, MessageContent, MessageSource,
    ProjectId, Reference, SessionId, TurnId,
};
#[cfg(test)]
use ash_core::{BranchId, Input};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use secrecy::{ExposeSecret, SecretString};
use std::collections::BTreeMap;
#[cfg(test)]
use std::sync::Arc;

const CONFIG_BYTES: usize = 64 * 1024;
const IDENTITY_BYTES: usize = 512;
const SENDER_BYTES: usize = 256;
const DELIVERY_ID_BYTES: usize = 128;
const DELIVERY_TEXT_BYTES: usize = 64 * 1024;
const REPLY_CONTEXT_BYTES: usize = 16 * 1024;
const CURSOR_BYTES: usize = 16 * 1024;
const DELIVERY_LIMIT: usize = 200;

// Used by queue queries whose first input is aliased as `i`. A historical
// message is still readable, but only a current account can authorize work.
pub(super) const CHANNEL_INPUT_HAS_LIVE_ROUTE: &str = "(
    json_extract(i.body,'$.source.kind') <> 'channel'
    OR EXISTS (
        SELECT 1 FROM bot_private_channel_inputs route
        WHERE route.input_id=i.id AND route.session_id=i.session_id
    ) OR (:fixture AND NOT EXISTS (
        SELECT 1 FROM bot_account_threads r WHERE r.session_id=i.session_id
    ))
)";

fn bot_thread_owner(c: &Connection, session: SessionId) -> Result<Option<SessionId>> {
    c.query_row(
        "SELECT owner_id FROM bot_threads WHERE session_id=?1",
        [session.to_string()],
        |r| id(r, "owner_id"),
    )
    .optional()
    .map_err(db)
}

fn channel_credential(c: &Connection, account: &str) -> Result<Option<SecretString>> {
    c.query_row(
        "SELECT secret FROM channel_credentials WHERE account_id=?1",
        [account],
        |row| row.get::<_, String>(0).map(SecretString::from),
    )
    .optional()
    .map_err(db)
}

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
        "SELECT s.*,b.enabled FROM bots b JOIN sessions s ON s.id=b.session_id WHERE NOT EXISTS (SELECT 1 FROM bot_threads t WHERE t.session_id=b.session_id) ORDER BY s.id",
        [],
        bot_row,
    )
}

pub(super) fn bot_enabled(c: &Connection, id: SessionId) -> Result<Option<bool>> {
    c.query_row(
        "SELECT b.enabled AND COALESCE(owner.enabled,1) FROM bots b
         LEFT JOIN bot_threads t ON t.session_id=b.session_id
         LEFT JOIN bots owner ON owner.session_id=t.owner_id WHERE b.session_id=?1",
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

pub(super) fn allowed_projects(c: &Connection, bot: SessionId) -> Result<Vec<ProjectId>> {
    query(
        c,
        "SELECT project_id FROM bot_allowed_projects WHERE bot_id=COALESCE((SELECT owner_id FROM bot_threads WHERE session_id=?1),?1) ORDER BY project_id",
        [bot.to_string()],
        |row| id(row, "project_id"),
    )
}

fn save_allowed_projects(
    tx: &Transaction<'_>,
    bot: SessionId,
    projects: &[ProjectId],
) -> Result<()> {
    for project in projects {
        super::get_project(tx, *project)?;
        if tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM bot_workspaces WHERE project_id=?1)",
                [project.to_string()],
                |row| row.get::<_, bool>(0),
            )
            .map_err(db)?
        {
            return Err(AppError::Forbidden.into());
        }
    }
    tx.execute(
        "DELETE FROM bot_allowed_projects WHERE bot_id=?1",
        [bot.to_string()],
    )
    .map_err(db)?;
    for project in projects {
        tx.execute(
            "INSERT INTO bot_allowed_projects(bot_id,project_id) VALUES(?1,?2)",
            params![bot.to_string(), project.to_string()],
        )
        .map_err(db)?;
    }
    Ok(())
}

pub(super) fn workspace_allowed(
    c: &Connection,
    root: SessionId,
    workspace: ProjectId,
) -> Result<bool> {
    if bot_enabled(c, root)?.is_none() {
        return Ok(true);
    }
    if super::workspaces::project_in(c, root)? == workspace {
        return Ok(true);
    }
    let project = super::get_project(c, workspace)?;
    if project.archived {
        return Ok(false);
    }
    c.query_row("SELECT EXISTS(SELECT 1 FROM bot_allowed_projects a WHERE a.bot_id=COALESCE((SELECT owner_id FROM bot_threads WHERE session_id=?1),?1) AND a.project_id=?2) AND NOT EXISTS(SELECT 1 FROM bot_workspaces w WHERE w.project_id=?2)", params![root.to_string(),workspace.to_string()], |row| row.get(0)).map_err(db)
}

pub(super) fn create_bot(
    c: &mut Connection,
    value: Session,
    enabled: bool,
    request: CreateBot,
    directory: std::path::PathBuf,
) -> Result<()> {
    // A Bot owns the root Session; child sessions are tasks, never bots.
    if value.parent_id.is_some() || value.root_id != value.id || request.id != value.id {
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
    tx.execute("INSERT INTO projects(id,directory,name,sort_order) VALUES(?1,?2,?3,(SELECT coalesce(max(sort_order),-1)+1 FROM projects))", params![value.project_id.to_string(),directory.to_string_lossy(),request.config.name]).map_err(db)?;
    super::create_session_in(&tx, &value, None)?;
    tx.execute(
        "INSERT INTO bots(session_id,enabled,creation_spec,model_override) VALUES(?1,?2,?3,?4)",
        params![value.id.to_string(), enabled, spec, request.config.model],
    )
    .map_err(db)?;
    tx.execute(
        "INSERT INTO bot_workspaces(project_id,bot_id) VALUES(?1,?2)",
        params![value.project_id.to_string(), value.id.to_string()],
    )
    .map_err(db)?;
    save_allowed_projects(&tx, value.id, &request.config.allowed_projects)?;
    tx.commit().map_err(db)?;
    Ok(())
}

/// Persist bot configuration and scheduler enablement under the session revision.
pub(super) fn update_bot(
    c: &mut Connection,
    value: Session,
    enabled: bool,
    expected: u64,
    model_override: Option<String>,
    allowed_projects: Vec<ProjectId>,
) -> Result<()> {
    let tx = c.transaction().map_err(db)?;
    let (previous, _) = bot(&tx, value.id)?;
    if value.root_id != previous.root_id
        || value.project_id != previous.project_id
        || value.parent_id != previous.parent_id
    {
        return Err(AppError::Conflict.into());
    }
    super::update_session_in(&tx, &value, expected)?;
    tx.execute(
        "UPDATE bots SET enabled=?2,model_override=?3 WHERE session_id=?1",
        params![value.id.to_string(), enabled, model_override],
    )
    .map_err(db)?;
    save_allowed_projects(&tx, value.id, &allowed_projects)?;
    tx.commit().map_err(db)?;
    Ok(())
}

#[cfg(test)]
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
    match transport {
        ChannelTransport::Local => Ok(()),
        ChannelTransport::Feishu { app_id } | ChannelTransport::Qq { app_id } => {
            required(app_id, SENDER_BYTES)
        }
        ChannelTransport::Weixin { bot_id } => required(bot_id, SENDER_BYTES),
    }
}

#[cfg(test)]
pub(super) fn save_channel(
    c: &mut Connection,
    value: ChannelConfiguration,
    credential: Option<SecretString>,
) -> Result<()> {
    let tx = c.transaction().map_err(db)?;
    save_channel_in(&tx, value, credential)?;
    tx.commit().map_err(db)?;
    Ok(())
}

#[cfg(test)]
fn save_channel_in(
    tx: &Transaction<'_>,
    value: ChannelConfiguration,
    credential: Option<SecretString>,
) -> Result<()> {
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
    let config = encode(&value)?;
    if config.len() > CONFIG_BYTES {
        return Err(AppError::PayloadTooLarge.into());
    }
    match bot(tx, value.bot_id) {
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
    match channel(tx, &value.id) {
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
    if value.enabled
        && value.transport != ChannelTransport::Local
        && channels(tx, None)?.iter().any(|other| {
            other.id != value.id
                && other.enabled
                && other.transport == value.transport
                && other.conversation == value.conversation
        })
    {
        return Err(AppError::Conflict.into());
    }
    if let Some(secret) = credential.as_ref() {
        let account = value.transport.account_id().ok_or(AppError::Forbidden)?;
        save_credential(tx, &account, secret)?;
    }
    Ok(())
}

fn save_credential(tx: &Transaction<'_>, account: &str, secret: &SecretString) -> Result<()> {
    let secret = secret.expose_secret();
    bounded(secret, 4096)?;
    if secret.trim().is_empty() || secret.chars().any(char::is_control) {
        return Err(AshError::Config("无效的渠道凭证".into()));
    }
    // Re-saving identical bytes doesn't reconnect a healthy worker.
    tx.execute(
        "INSERT INTO channel_credentials(account_id,secret,version) VALUES(?1,?2,?3)
         ON CONFLICT(account_id) DO UPDATE SET secret=excluded.secret,version=excluded.version
         WHERE channel_credentials.secret<>excluded.secret",
        params![account, secret, uuid::Uuid::new_v4().to_string()],
    )
    .map_err(db)?;
    Ok(())
}

fn auto_account_row(row: &Row<'_>) -> rusqlite::Result<BotAutoAccount> {
    Ok(BotAutoAccount {
        bot_id: id(row, "bot_id")?,
        transport: decode(row.get("transport")?)?,
    })
}

fn auto_account(c: &Connection, account: &str) -> Result<Option<BotAutoAccount>> {
    c.query_row(
        "SELECT bot_id,transport FROM bot_channel_accounts WHERE account_id=?1",
        [account],
        auto_account_row,
    )
    .optional()
    .map_err(db)
}

fn save_bot_auto_account(
    c: &mut Connection,
    value: BotAutoAccount,
    credential: Option<SecretString>,
) -> Result<BotAutoAccount> {
    let tx = c.transaction().map_err(db)?;
    save_bot_account_in(&tx, &value, credential.as_ref())?;
    tx.commit().map_err(db)?;
    Ok(value)
}

fn save_bot_account_in(
    tx: &Transaction<'_>,
    value: &BotAutoAccount,
    credential: Option<&SecretString>,
) -> Result<()> {
    validate_transport(&value.transport)?;
    let account = value.transport.account_id().ok_or(AppError::Forbidden)?;
    bot(tx, value.bot_id)?;
    if bot_thread_owner(tx, value.bot_id)?.is_some() {
        return Err(AppError::NotFound.into());
    }
    if auto_account(tx, &account)?.is_some_and(|existing| existing.bot_id != value.bot_id) {
        return Err(AppError::Conflict.into());
    }
    if let Some(secret) = credential {
        save_credential(tx, &account, secret)?;
    } else if channel_credential(tx, &account)?.is_none() {
        return Err(AshError::Config("请填写渠道凭证".into()));
    }
    tx.execute(
        "INSERT INTO bot_channel_accounts(account_id,bot_id,transport) VALUES(?1,?2,?3)
         ON CONFLICT(account_id) DO NOTHING",
        params![account, value.bot_id.to_string(), encode(&value.transport)?],
    )
    .map_err(db)?;
    Ok(())
}

fn save_weixin_login(
    c: &mut Connection,
    bot_id: SessionId,
    ilink_bot_id: String,
    token: SecretString,
) -> Result<BotAutoAccount> {
    let tx = c.transaction().map_err(db)?;
    let id = format!("weixin:{ilink_bot_id}");
    let current = auto_account(&tx, &id)?;
    if current
        .as_ref()
        .is_some_and(|account| account.bot_id != bot_id)
    {
        return Err(AppError::Conflict.into());
    }
    let account = current.unwrap_or(BotAutoAccount {
        bot_id,
        transport: ChannelTransport::Weixin {
            bot_id: ilink_bot_id,
        },
    });
    save_bot_account_in(&tx, &account, Some(&token))?;
    tx.commit().map_err(db)?;
    Ok(account)
}

fn receive_from_account(
    c: &mut Connection,
    owner: BotAutoAccount,
    credential_version: Option<String>,
    session: Session,
    name: String,
    input: ChannelInput,
) -> Result<Option<(Item, bool)>> {
    let account = owner.transport.account_id().ok_or(AppError::Forbidden)?;
    let tx = c.transaction().map_err(db)?;
    let Some(current) = auto_account(&tx, &account)? else {
        return Ok(None);
    };
    if current.bot_id != owner.bot_id
        || current.transport != owner.transport
        || !current
            .transport
            .is_private_conversation(&input.conversation, &input.sender)
    {
        return Ok(None);
    }
    let live_version = tx
        .query_row(
            "SELECT version FROM channel_credentials WHERE account_id=?1",
            [&account],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(db)?;
    if live_version.is_none() || credential_version != live_version {
        return Ok(None);
    }
    let existing = tx
        .query_row(
            "SELECT c.* FROM bot_account_threads r
         JOIN bot_threads t ON t.session_id=r.session_id
         JOIN channels c ON c.bot_id=t.session_id
         WHERE r.account_id=?1 AND r.conversation=?2 AND t.owner_id=?3",
            params![account, &input.conversation, owner.bot_id.to_string()],
            channel_row,
        )
        .optional()
        .map_err(db)?;
    let channel = match existing {
        Some(channel) => channel,
        None => {
            let channel = ChannelConfiguration {
                id: session.id.to_string(),
                name,
                bot_id: session.id,
                transport: current.transport,
                conversation: input.conversation.clone(),
                enabled: true,
            };
            register_bot_thread(&tx, owner.bot_id, session, &channel)?;
            tx.execute(
                "INSERT INTO channels(id,bot_id,config,enabled) VALUES(?1,?2,?3,1)",
                params![channel.id, channel.bot_id.to_string(), encode(&channel)?],
            )
            .map_err(db)?;
            tx.execute("INSERT INTO bot_account_threads(session_id,account_id,conversation) VALUES(?1,?2,?3)",
                params![channel.bot_id.to_string(), account, channel.conversation]).map_err(db)?;
            channel
        }
    };
    let accepted = match receive_in(&tx, &channel, input) {
        Ok(accepted) => accepted,
        Err(AshError::App(AppError::Forbidden | AppError::Busy)) => return Ok(None),
        Err(error) => return Err(error),
    };
    tx.commit().map_err(db)?;
    Ok(Some(accepted))
}

fn register_bot_thread(
    tx: &Transaction<'_>,
    owner: SessionId,
    session: Session,
    channel: &ChannelConfiguration,
) -> Result<()> {
    let (root, enabled) = bot(tx, owner)?;
    if bot_thread_owner(tx, owner)?.is_some()
        || session.project_id != root.project_id
        || session.id != session.root_id
        || session.parent_id.is_some()
        || session.id != channel.bot_id
        || channel.transport.account_id().is_none()
    {
        return Err(AppError::Conflict.into());
    }
    required(&channel.name, SENDER_BYTES)?;
    super::create_session_in(tx, &session, None)?;
    tx.execute(
        "INSERT INTO bots(session_id,enabled,creation_spec,model_override) VALUES(?1,?2,'{}',NULL)",
        params![session.id.to_string(), enabled],
    )
    .map_err(db)?;
    tx.execute(
        "INSERT INTO bot_threads(session_id,owner_id) VALUES(?1,?2)",
        params![session.id.to_string(), owner.to_string()],
    )
    .map_err(db)?;
    Ok(())
}

#[cfg(test)]
pub(super) fn delete_channel(c: &mut Connection, id: String) -> Result<()> {
    let tx = c.transaction().map_err(db)?;
    let binding = channel(&tx, &id)?;
    if bot_thread_owner(&tx, binding.bot_id)?.is_some() {
        return Err(AshError::Config(
            "请停用或删除该外部会话，而不是移除绑定".into(),
        ));
    }
    let changed = tx
        .execute("DELETE FROM channels WHERE id=?1", [id])
        .map_err(db)?;
    if changed == 0 {
        return Err(AppError::NotFound.into());
    }
    tx.commit().map_err(db)?;
    Ok(())
}

fn channel_origin(config: &ChannelConfiguration, sender: &str) -> MessageSource {
    MessageSource::Channel {
        channel_id: config.id.clone(),
        sender: sender.to_owned(),
    }
}

#[cfg(test)]
pub(super) fn receive(
    c: &mut Connection,
    channel_id: &str,
    input: ChannelInput,
) -> Result<(Item, bool)> {
    let tx = c.transaction().map_err(db)?;
    let config = channel(&tx, channel_id)?;
    let accepted = receive_in(&tx, &config, input)?;
    tx.commit().map_err(db)?;
    Ok(accepted)
}

fn receive_in(
    tx: &Transaction<'_>,
    config: &ChannelConfiguration,
    input: ChannelInput,
) -> Result<(Item, bool)> {
    let channel_id = &config.id;
    // Deduplication and canonical request validation precede every enabled check.
    if let Some((stored, sender, conversation, reply_context)) = tx
        .query_row(
            "SELECT input_id,sender,conversation,reply_context FROM channel_inputs WHERE channel_id=?1 AND external_id=?2",
            params![channel_id, &input.external_id],
            |row| {
                Ok((
                    id::<ItemId>(row, "input_id")?,
                    row.get::<_, String>("sender")?,
                    row.get::<_, String>("conversation")?,
                    row.get::<_, Option<String>>("reply_context")?,
                ))
            },
        )
        .optional()
        .map_err(db)?
    {
        let message = transactions::get_item(tx, stored)?;
        if message.session_id != config.bot_id
            || sender != input.sender
            || conversation != input.conversation
            || reply_context != input.reply_context
            || input_content(&message)? != input.input
        {
            return Err(AppError::Conflict.into());
        }
        return Ok((message, false));
    }
    if !config.enabled {
        return Err(AppError::Busy.into());
    }
    if input.conversation != config.conversation {
        return Err(AppError::Forbidden.into());
    }
    // A paused Bot still accepts and durably queues a fresh request; only the
    // scheduler decides when dispatch resumes. Channel disablement rejects here.
    let (bot, _) = bot(tx, config.bot_id)?;
    required(&input.external_id, IDENTITY_BYTES)?;
    required(&input.conversation, IDENTITY_BYTES)?;
    required(&input.sender, SENDER_BYTES)?;
    bounded_optional(&input.reply_context, REPLY_CONTEXT_BYTES)?;
    input.input.validate()?;
    let message = transactions::submit_in(
        tx,
        &transactions::SubmissionRequest {
            branch_id: bot.selected_branch_id,
            item_id: ItemId::new(),
            turn_id: TurnId::new(),
            mode: InputMode::Followup,
            source: channel_origin(config, &input.sender),
            input: input.input,
            reply_to: None,
            created_at: now(),
        },
    )?;
    tx.execute(
        "INSERT INTO channel_inputs(input_id,channel_id,external_id,sender,conversation,reply_context) VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            message.id.to_string(),
            channel_id,
            input.external_id,
            input.sender,
            input.conversation,
            input.reply_context
        ],
    )
    .map_err(db)?;
    Ok((message, true))
}

pub(super) fn input_owner(c: &Connection, input: ItemId) -> Result<SessionId> {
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
pub(super) fn validate_request_in(c: &Connection, bot: SessionId, request: ItemId) -> Result<()> {
    let valid: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM channel_inputs ci JOIN channels ch ON ch.id=ci.channel_id JOIN items i ON i.id=ci.input_id JOIN turns t ON t.id=i.turn_id JOIN items through ON through.id=t.consumed_through AND through.turn_id=t.id WHERE ci.input_id=?1 AND ch.bot_id=?2 AND i.session_id=?2 AND i.kind='message' AND json_extract(i.body,'$.source.kind')='channel' AND json_extract(i.body,'$.source.channel_id')=ci.channel_id AND json_extract(i.body,'$.source.sender')=ci.sender AND t.state_kind IN ('running','finished') AND i.position<=through.position)",
        params![request.to_string(),bot.to_string()], |row|row.get(0)
    ).map_err(db)?;
    if !valid {
        return Err(AppError::Forbidden.into());
    }
    Ok(())
}

/// Map the child task input to the original channel input while both identities
/// still exist. The task input's session must be a direct child of the same bot.
pub(super) fn associate_task_in(tx: &Transaction<'_>, task: ItemId, origin: ItemId) -> Result<()> {
    if let Some(existing) = tx
        .query_row(
            "SELECT channel_input_id FROM bot_tasks WHERE task_input_id=?1",
            [task.to_string()],
            |row| id::<ItemId>(row, "channel_input_id"),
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
    let task_item = match transactions::get_item(tx, task) {
        Ok(item) => item,
        Err(AshError::App(AppError::NotFound)) => return Err(AppError::Conflict.into()),
        Err(error) => return Err(error),
    };
    let source_valid = match &task_item.body {
        ItemBody::Message {
            source:
                MessageSource::Agent {
                    source: Reference::Item { target },
                },
            submission: Some(submission),
            ..
        } if target.session_id == bot && submission.original_mode == InputMode::Followup => {
            match super::operations::validate_source(tx, target) {
                Ok(()) => true,
                Err(AshError::App(AppError::Forbidden | AppError::NotFound)) => false,
                Err(error) => return Err(error),
            }
        }
        ItemBody::Message {
            source:
                MessageSource::Agent {
                    source: Reference::Invocation { target },
                },
            submission: Some(submission),
            ..
        } if target.session_id == bot && submission.original_mode == InputMode::Followup => {
            match transactions::get_turn(tx, target.turn_id) {
                Ok(turn) => turn.session_id == bot,
                Err(AshError::App(AppError::NotFound)) => false,
                Err(error) => return Err(error),
            }
        }
        _ => false,
    };
    if !source_valid {
        return Err(AppError::Conflict.into());
    }
    let inserted = tx
        .execute(
            "INSERT INTO bot_tasks(task_input_id,channel_input_id)
             SELECT ?1,?2 WHERE EXISTS(
                SELECT 1 FROM items task JOIN sessions s ON s.id=task.session_id
                WHERE task.id=?1 AND task.kind='message' AND json_type(task.body,'$.submission')='object'
                AND s.parent_id=?3 AND s.root_id=?3)",
            params![task.to_string(), origin.to_string(), bot.to_string()],
        )
        .map_err(db)?;
    if inserted != 1 {
        return Err(AppError::Conflict.into());
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn associate_task(c: &mut Connection, task: ItemId, origin: ItemId) -> Result<()> {
    let tx = c.transaction().map_err(db)?;
    associate_task_in(&tx, task, origin)?;
    tx.commit().map_err(db)?;
    Ok(())
}

/// Source channel inputs for a report: claimed+consumed inputs of the execution
/// that either map through bot_tasks or are themselves an inbound channel input.
/// Unrelated injected inputs and unmapped task inputs never become reply routes.
pub(super) fn task_sources_in(c: &Connection, execution: TurnId) -> Result<Vec<ItemId>> {
    let sources = query(
        c,
        "SELECT coalesce(task.channel_input_id,i.id) AS source FROM items i JOIN turns t ON t.id=i.turn_id JOIN items through ON through.id=t.consumed_through AND through.turn_id=t.id LEFT JOIN bot_tasks task ON task.task_input_id=i.id WHERE i.turn_id=?1 AND i.position<=through.position AND json_type(i.body,'$.submission')='object' AND (task.channel_input_id IS NOT NULL OR EXISTS(SELECT 1 FROM channel_inputs ci WHERE ci.input_id=i.id)) ORDER BY i.position",
        [execution.to_string()],
        |row| id(row, "source"),
    )?;
    let mut seen = std::collections::HashSet::new();
    Ok(sources
        .into_iter()
        .filter(|source| seen.insert(*source))
        .collect())
}

/// Resolve a completed report without trusting the request IDs rendered in its body.
fn finished_reply_input(
    tx: &Transaction<'_>,
    turn: &ash_core::Turn,
    through: ItemId,
) -> Result<Option<ItemId>> {
    let first = tx
        .query_row(
            "SELECT i.id, json_extract(i.body,'$.source.kind') AS source,
                json_extract(i.body,'$.source.execution.turn_id') AS child_turn,
                json_extract(i.body,'$.source.execution.session_id') AS child_session
         FROM items i JOIN items consumed ON consumed.id=?3 AND consumed.turn_id=i.turn_id
         WHERE i.turn_id=?1 AND i.session_id=?2 AND i.position=0 AND i.position<=consumed.position
           AND i.kind='message' AND json_type(i.body,'$.submission')='object'",
            params![
                turn.id.to_string(),
                turn.session_id.to_string(),
                through.to_string()
            ],
            |row| {
                Ok((
                    id::<ItemId>(row, "id")?,
                    row.get::<_, String>("source")?,
                    row.get::<_, Option<String>>("child_turn")?,
                    row.get::<_, Option<String>>("child_session")?,
                ))
            },
        )
        .optional()
        .map_err(db)?;
    match first {
        Some((id, source, _, _)) if source == "channel" => Ok(Some(id)),
        Some((report, source, Some(child_turn), Some(child_session)))
            if source == "agent_finished" =>
        {
            let expected = ItemId::from(uuid::Uuid::new_v5(
                &uuid::Uuid::NAMESPACE_OID,
                format!("ash.agent_finished/{child_turn}").as_bytes(),
            ));
            if report != expected {
                return Ok(None);
            }
            let origins = query(
                tx,
                "SELECT DISTINCT task.channel_input_id FROM turns child_turn
                 JOIN sessions child ON child.id=child_turn.session_id AND child.parent_id=?1 AND child.root_id=?1
                 JOIN items consumed ON consumed.id=child_turn.consumed_through AND consumed.turn_id=child_turn.id
                 JOIN items i ON i.turn_id=child_turn.id AND i.position<=consumed.position
                 JOIN bot_tasks task ON task.task_input_id=i.id
                 WHERE child_turn.id=?2 AND child.id=?3 AND child_turn.state_kind='finished'
                   AND json_type(i.body,'$.submission')='object'
                 LIMIT 2",
                params![turn.session_id.to_string(), child_turn, child_session],
                |row| id::<ItemId>(row, "channel_input_id"),
            )?;
            Ok(match origins.as_slice() {
                [origin] => Some(*origin),
                _ => None,
            })
        }
        _ => Ok(None),
    }
}

/// Only a confirmed primary channel input or its trusted completion report can authorize a reply.
/// An existing (including legacy/tool-originated) delivery is never superseded.
pub(super) fn enqueue_finished_reply(
    tx: &Transaction<'_>,
    turn: &ash_core::Turn,
    at: &str,
) -> Result<()> {
    let ash_core::TurnState::Finished {
        execution: ash_core::TurnKind::Conversation,
        consumed_through: Some(through),
        ..
    } = &turn.state
    else {
        return Ok(());
    };
    let Some(origin) = finished_reply_input(tx, turn, *through)? else {
        return Ok(());
    };
    tx.execute(
        "WITH request AS (
            SELECT ci.input_id, ci.channel_id, ci.external_id, ci.conversation, ci.reply_context
            FROM items i
            JOIN channel_inputs ci ON ci.input_id=i.id
            JOIN channels c ON c.id=ci.channel_id AND c.bot_id=i.session_id AND c.enabled=1
            WHERE i.id=?3 AND i.session_id=?2 AND i.position=0
              AND i.kind='message' AND json_type(i.body,'$.submission')='object'
              AND json_extract(i.body,'$.source.kind')='channel'
              AND json_extract(i.body,'$.source.channel_id')=ci.channel_id
              AND json_extract(i.body,'$.source.sender')=ci.sender
              AND (EXISTS (
                     SELECT 1 FROM bot_private_channel_inputs route
                     JOIN bot_account_threads account ON account.session_id=route.session_id
                     JOIN channel_credentials credential ON credential.account_id=account.account_id
                     WHERE route.input_id=i.id AND route.session_id=i.session_id
                       AND account.account_id=json_extract(c.config,'$.transport.kind') || ':' ||
                           coalesce(json_extract(c.config,'$.transport.app_id'),json_extract(c.config,'$.transport.bot_id'))
                   ) OR (?6 AND json_extract(c.config,'$.transport.kind')='local'))
              AND NOT EXISTS (SELECT 1 FROM channel_deliveries d WHERE d.input_id=ci.input_id)
          ), answer AS (
            SELECT json_extract(part.value,'$.text') AS text
            FROM request, items i, json_each(i.body,'$.content') part
            WHERE i.turn_id=?1 AND i.session_id=?2 AND i.kind='message'
              AND json_extract(i.body,'$.source.kind')='assistant'
              AND json_type(i.body,'$.submission')='null'
              AND json_extract(part.value,'$.kind')='text'
            ORDER BY i.position DESC, CAST(part.key AS INTEGER) DESC LIMIT 1
          )
          INSERT INTO channel_deliveries(id,channel_id,input_id,external_id,conversation,reply_context,sequence,text,state,attempts,created_at,updated_at)
          SELECT ?4, channel_id, input_id, external_id, conversation, reply_context, 1, text, 'pending', 0, ?5, ?5
          FROM request, answer WHERE trim(text,?7)<>'' AND length(CAST(text AS BLOB))<=?8",
        params![
            turn.id.to_string(), turn.session_id.to_string(), origin.to_string(),
            format!("native-final:{}", turn.id), at, cfg!(test), crate::COPY_WHITESPACE,
            DELIVERY_TEXT_BYTES as u32,
        ],
    ).map_err(db)?;
    Ok(())
}

#[cfg(test)]
pub(super) fn enqueue_reply(
    c: &mut Connection,
    bot: SessionId,
    id: String,
    input_id: ItemId,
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
    validate_request_in(&tx, bot, input_id).map_err(|error| match error {
        AshError::App(AppError::Forbidden) => AppError::Conflict.into(),
        other => other,
    })?;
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
    if matches!(config.transport, ChannelTransport::Qq { .. }) && sequence > 4 {
        return Err(AppError::Conflict.into());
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
    let is_fixture = cfg!(test);
    let Some(id) = tx
        .query_row(
            "SELECT d.id FROM channel_deliveries d
             JOIN channels c ON c.id=d.channel_id
             JOIN bots b ON b.session_id=c.bot_id
             WHERE d.state='pending' AND c.enabled=1 AND b.enabled=1
             AND (EXISTS (
                     SELECT 1 FROM bot_private_channel_inputs route
                     JOIN bots owner ON owner.session_id=route.owner_id
                     WHERE route.input_id=d.input_id AND route.session_id=c.bot_id AND owner.enabled=1
                  ) OR (?1 AND NOT EXISTS (SELECT 1 FROM bot_account_threads r WHERE r.session_id=c.bot_id)))
             AND NOT EXISTS (SELECT 1 FROM channel_deliveries active
                 WHERE active.channel_id=d.channel_id AND active.state='sending')
             ORDER BY d.rowid LIMIT 1",
            [is_fixture],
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

/// Persist an operator's enable or disable action independently of scheduling.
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

/// An interrupted send becomes Unknown and is never automatically retried.
/// Recovery does not change operator enablement or pending deliveries.
pub(super) fn recover(c: &mut Connection, at: &str) -> Result<usize> {
    c.execute(
        "UPDATE channel_deliveries SET state='unknown',updated_at=max(updated_at,?1)
         WHERE state='sending'",
        [at],
    )
    .map_err(db)
}

impl Store {
    pub async fn bots(&self) -> Result<Vec<(Session, bool)>> {
        self.call(|c| bots(c)).await
    }
    pub async fn bot(&self, id: SessionId) -> Result<(Session, bool)> {
        self.call(move |c| bot(c, id)).await
    }
    pub async fn bot_allowed_projects(&self, bot: SessionId) -> Result<Vec<ProjectId>> {
        self.call(move |c| allowed_projects(c, bot)).await
    }
    pub async fn bot_workspace_allowed(
        &self,
        root: SessionId,
        workspace: ProjectId,
    ) -> Result<bool> {
        self.call(move |c| workspace_allowed(c, root, workspace))
            .await
    }
    pub async fn bot_enabled(&self, id: SessionId) -> Result<Option<bool>> {
        self.call(move |c| bot_enabled(c, id)).await
    }
    pub async fn bot_model_override(&self, id: SessionId) -> Result<Option<String>> {
        self.call(move |c| {
            c.query_row(
                "SELECT CASE WHEN t.owner_id IS NULL THEN b.model_override ELSE owner.model_override END FROM bots b
                 LEFT JOIN bot_threads t ON t.session_id=b.session_id LEFT JOIN bots owner ON owner.session_id=t.owner_id
                 WHERE b.session_id=?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .map_err(db)
        })
        .await
    }
    pub async fn bot_thread_owner(&self, session: SessionId) -> Result<Option<SessionId>> {
        self.call(move |c| bot_thread_owner(c, session)).await
    }
    pub async fn bot_threads(&self, owner: SessionId) -> Result<Vec<crate::BotThreadView>> {
        self.call(move |c| {
            query(
                c,
                "SELECT t.session_id,c.id AS channel_id,s.title,s.name,
                    (SELECT json_extract(i.body,'$.submission.created_at')
                     FROM channel_inputs ci JOIN items i ON i.id=ci.input_id
                     WHERE ci.channel_id=c.id ORDER BY ci.rowid DESC LIMIT 1) AS last_received_at
             FROM bot_threads t
             JOIN sessions s ON s.id=t.session_id LEFT JOIN channels c ON c.bot_id=t.session_id
             WHERE t.owner_id=?1 ORDER BY s.created_at,s.id",
                [owner.to_string()],
                |row| {
                    Ok(crate::BotThreadView {
                        session_id: id(row, "session_id")?,
                        last_received_at: row.get("last_received_at")?,
                        channel_id: row
                            .get::<_, Option<String>>("channel_id")?
                            .unwrap_or_default(),
                        name: row
                            .get::<_, Option<String>>("title")?
                            .unwrap_or(row.get("name")?),
                    })
                },
            )
        })
        .await
    }
    pub async fn bot_creation(&self, id: SessionId) -> Result<Option<CreateBot>> {
        self.call(move |c| bot_creation(c, id)).await
    }
    pub async fn create_bot(
        &self,
        value: Session,
        enabled: bool,
        request: CreateBot,
        directory: std::path::PathBuf,
    ) -> Result<()> {
        self.call(move |c| create_bot(c, value, enabled, request, directory))
            .await
    }
    pub async fn update_bot(
        &self,
        value: Session,
        enabled: bool,
        expected: u64,
        model_override: Option<String>,
        allowed_projects: Vec<ProjectId>,
    ) -> Result<()> {
        self.call(move |c| {
            update_bot(
                c,
                value,
                enabled,
                expected,
                model_override,
                allowed_projects,
            )
        })
        .await
    }
    pub async fn set_bot_enabled(&self, id: SessionId, enabled: bool) -> Result<()> {
        self.call(move |c| set_enabled(c, id, enabled)).await
    }
    #[cfg(test)]
    pub async fn channels(&self, bot: Option<SessionId>) -> Result<Vec<ChannelConfiguration>> {
        self.call(move |c| channels(c, bot)).await
    }
    pub async fn native_channels(&self) -> Result<Vec<ChannelConfiguration>> {
        self.call(|c| query(c, "SELECT c.* FROM channels c JOIN bot_account_threads r ON r.session_id=c.bot_id ORDER BY c.id", [], channel_row)).await
    }
    #[cfg(test)]
    pub async fn channel(&self, id: String) -> Result<ChannelConfiguration> {
        self.call(move |c| channel(c, &id)).await
    }
    #[cfg(test)]
    pub async fn save_channel(&self, value: ChannelConfiguration) -> Result<()> {
        self.save_channel_with_credential(value, None).await
    }
    #[cfg(test)]
    pub async fn save_channel_with_credential(
        &self,
        value: ChannelConfiguration,
        credential: Option<SecretString>,
    ) -> Result<()> {
        self.call(move |c| save_channel(c, value, credential)).await
    }
    pub async fn bot_auto_accounts(&self) -> Result<Vec<BotAutoAccount>> {
        self.call(|c| {
            query(
                c,
                "SELECT bot_id,transport FROM bot_channel_accounts ORDER BY account_id",
                [],
                auto_account_row,
            )
        })
        .await
    }
    pub async fn save_bot_auto_account(
        &self,
        account: BotAutoAccount,
        credential: Option<SecretString>,
    ) -> Result<BotAutoAccount> {
        self.call(move |c| save_bot_auto_account(c, account, credential))
            .await
    }
    pub async fn save_weixin_login(
        &self,
        bot: SessionId,
        id: String,
        token: SecretString,
    ) -> Result<BotAutoAccount> {
        self.call(move |c| save_weixin_login(c, bot, id, token))
            .await
    }
    pub async fn delete_bot_auto_account(&self, bot: SessionId, account: String) -> Result<()> {
        self.call(move |c| {
            let deleted = c
                .execute(
                    "DELETE FROM bot_channel_accounts WHERE account_id=?1 AND bot_id=?2",
                    params![account, bot.to_string()],
                )
                .map_err(db)?;
            if deleted == 0 {
                return Err(AppError::NotFound.into());
            }
            Ok(())
        })
        .await
    }
    pub async fn receive_from_account(
        &self,
        account: BotAutoAccount,
        version: Option<String>,
        session: Session,
        name: String,
        input: ChannelInput,
    ) -> Result<Option<(Item, bool)>> {
        self.call(move |c| receive_from_account(c, account, version, session, name, input))
            .await
    }
    pub async fn channel_credential(&self, account: String) -> Result<Option<SecretString>> {
        self.call(move |c| channel_credential(c, &account)).await
    }
    pub async fn channel_credential_versions(&self) -> Result<BTreeMap<String, String>> {
        self.call(|c| {
            query(
                c,
                "SELECT account_id,version FROM channel_credentials",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map(|rows| rows.into_iter().collect())
        })
        .await
    }
    #[cfg(test)]
    pub async fn delete_channel(&self, id: String) -> Result<()> {
        self.call(move |c| delete_channel(c, id)).await
    }
    #[cfg(test)]
    pub async fn receive_channel(
        &self,
        channel: String,
        input: ChannelInput,
    ) -> Result<(Arc<Item>, bool)> {
        self.call(move |c| {
            Ok({
                let (message, fresh) = receive(c, &channel, input)?;
                (Arc::new(message), fresh)
            })
        })
        .await
    }
    pub async fn channel_input_owner(&self, input: ItemId) -> Result<SessionId> {
        self.call(move |c| input_owner(c, input)).await
    }
    #[cfg(test)]
    pub async fn associate_bot_task(&self, task: ItemId, origin: ItemId) -> Result<()> {
        self.call(move |c| associate_task(c, task, origin)).await
    }
    #[cfg(test)]
    pub async fn send_bot_task(
        &self,
        branch_id: BranchId,
        id: ItemId,
        input: Input,
        source: Reference,
        request: ItemId,
    ) -> Result<(Arc<Item>, bool)> {
        self.deliver_operation(
            branch_id,
            id,
            crate::AgentTask {
                input,
                request_id: Some(request),
            },
            source,
            InputMode::Followup,
            None,
        )
        .await
    }
    #[cfg(test)]
    pub async fn task_sources(&self, execution: TurnId) -> Result<Vec<ItemId>> {
        self.call(move |c| task_sources_in(c, execution)).await
    }
    #[cfg(test)]
    pub async fn enqueue_reply(
        &self,
        bot: SessionId,
        id: String,
        input_id: ItemId,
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

fn input_content(item: &Item) -> Result<ash_core::Input> {
    let ItemBody::Message {
        content,
        submission: Some(_),
        ..
    } = &item.body
    else {
        return Err(AppError::Conflict.into());
    };
    Ok(ash_core::Input {
        content: content
            .iter()
            .map(|value| match value {
                MessageContent::Text { text } => ash_core::Content::Text(text.clone()),
                MessageContent::Image {
                    media_type, data, ..
                } => ash_core::Content::Image {
                    media_type: media_type.clone(),
                    data: data.clone(),
                },
            })
            .collect(),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::bots::{BotConfiguration, ChannelReceipt, ChannelTransport};
    use ash_agent::AgentConfig;
    use ash_core::{BranchId, Input, ModelId, Turn, TurnResult, TurnState, Usage};

    fn directory(session: &Session) -> std::path::PathBuf {
        std::path::PathBuf::from(format!("/fixture/{}", session.id))
    }

    fn creation(session: &Session) -> CreateBot {
        CreateBot {
            id: session.id,
            config: BotConfiguration {
                name: session.name.clone(),
                profile: crate::BotProfile::builtin().unwrap(),
                allowed_projects: vec![],
                model: None,
                enabled: true,
            },
        }
    }

    async fn fixture() -> (tempfile::TempDir, Store, Session, ChannelConfiguration) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let id = SessionId::new();
        let at = now();
        let session = Session {
            id,
            project_id: ProjectId::new(),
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
            .create_bot(
                session.clone(),
                true,
                creation(&session),
                directory(&session),
            )
            .await
            .unwrap();
        let channel = ChannelConfiguration {
            id: "local".into(),
            name: "Local".into(),
            bot_id: id,
            transport: ChannelTransport::Local,
            conversation: "conversation-1".into(),
            enabled: true,
        };
        store.save_channel(channel.clone()).await.unwrap();
        (dir, store, session, channel)
    }

    #[tokio::test]
    async fn saving_first_auto_account_keeps_current_schema_and_persists_credential() {
        let (dir, store, owner, _) = fixture().await;
        let account = BotAutoAccount {
            bot_id: owner.id,
            transport: ChannelTransport::Qq {
                app_id: "account".into(),
            },
        };
        let account_id = account.transport.account_id().unwrap();
        store
            .save_bot_auto_account(account.clone(), Some("fixture-secret".into()))
            .await
            .unwrap();
        let version: i64 = store
            .call(|conn| {
                conn.pragma_query_value(None, "user_version", |row| row.get(0))
                    .map_err(db)
            })
            .await
            .unwrap();
        assert_eq!(version, ash_migrate::CURRENT_SCHEMA_VERSION);
        store.close().await.unwrap();

        let store = Store::open(dir.path()).await.unwrap();
        assert_eq!(store.bot_auto_accounts().await.unwrap(), vec![account]);
        let credential = store.channel_credential(account_id).await.unwrap().unwrap();
        assert_eq!(credential.expose_secret(), "fixture-secret");
        store.close().await.unwrap();
    }

    async fn create_route_bot(store: &Store, template: &Session) -> Session {
        let id = SessionId::new();
        let session = Session {
            id,
            root_id: id,
            project_id: ProjectId::new(),
            selected_branch_id: BranchId::new(),
            ..template.clone()
        };
        store
            .create_bot(
                session.clone(),
                true,
                creation(&session),
                directory(&session),
            )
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

    fn receipt(item: &Item) -> ChannelReceipt {
        ChannelReceipt {
            input_item_id: item.id,
            fresh: true,
        }
    }

    async fn accept_initial(store: &Store, turn: &Turn) -> Turn {
        store
            .confirm(
                turn.id,
                transactions::Confirmation {
                    expected_next_position: 1,
                    items: vec![],
                    consume: vec![],
                    accept_initial: true,
                    usage: Usage::default(),
                },
                Default::default(),
            )
            .await
            .unwrap()
            .0
    }

    async fn claim(store: &Store, branch: BranchId) -> (Arc<Item>, Turn) {
        let (item, turn) = store
            .claim_authorized(branch, super::super::StartPermission::Queued)
            .await
            .unwrap()
            .unwrap();
        let turn = accept_initial(store, &turn).await;
        (item, turn)
    }

    async fn item_branch(store: &Store, item: &Item) -> BranchId {
        store.turn(item.turn_id).await.unwrap().branch_id
    }

    async fn assistant_text(store: &Store, turn: &Turn, text: &[&str]) {
        store
            .confirm(
                turn.id,
                transactions::Confirmation {
                    expected_next_position: 1,
                    items: text
                        .iter()
                        .enumerate()
                        .map(|(index, text)| Item {
                            id: ItemId::new(),
                            session_id: turn.session_id,
                            turn_id: turn.id,
                            position: 1 + index as u64,
                            body: ItemBody::Message {
                                source: MessageSource::Assistant,
                                content: vec![MessageContent::Text {
                                    text: (*text).into(),
                                }],
                                submission: None,
                                reply_to: None,
                            },
                            provider: None,
                        })
                        .collect(),
                    consume: vec![],
                    accept_initial: false,
                    usage: Usage::default(),
                },
                Default::default(),
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn finishing_and_enqueuing_last_assistant_text_are_atomic() {
        let (_dir, store, session, channel) = fixture().await;
        let mut incoming = incoming("external", "alice", "hello");
        incoming.reply_context = Some("context".into());
        let (input, _) = store.receive_channel(channel.id, incoming).await.unwrap();
        let (_, turn) = claim(&store, session.selected_branch_id).await;
        assistant_text(&store, &turn, &["draft text", "final text"]).await;
        store.call(|c| c.execute_batch("CREATE TEMP TRIGGER fail_auto_reply BEFORE INSERT ON channel_deliveries BEGIN SELECT RAISE(FAIL,'injected outbox failure'); END;").map_err(db)).await.unwrap();
        let success = TurnResult::Stopped(ash_core::StopReason::EndTurn);
        assert!(store
            .finish_execution(turn.id, success.clone(), Usage::default())
            .await
            .is_err());
        assert!(matches!(
            store.turn(turn.id).await.unwrap().state,
            TurnState::Running { .. }
        ));
        assert!(store.claim_delivery().await.unwrap().is_none());
        store
            .call(|c| c.execute_batch("DROP TRIGGER fail_auto_reply").map_err(db))
            .await
            .unwrap();
        store
            .finish_execution(turn.id, success, Usage::default())
            .await
            .unwrap();
        let (reply, _) = store.claim_delivery().await.unwrap().unwrap();
        assert_eq!(reply.input_id, input.id);
        assert_eq!(reply.external_id, "external");
        assert_eq!(reply.reply_context.as_deref(), Some("context"));
        assert_eq!(reply.text, "final text");
        assert_eq!(reply.sequence, 1);
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_trusted_child_report_can_complete_the_original_channel_request() {
        let (_dir, store, root, channel) = fixture().await;
        let (origin, _) = store
            .receive_channel(channel.id, incoming("delegated", "alice", "delegate"))
            .await
            .unwrap();
        let (_, request_turn) = claim(&store, root.selected_branch_id).await;
        let child = Session {
            id: SessionId::new(),
            parent_id: Some(root.id),
            root_id: root.id,
            selected_branch_id: BranchId::new(),
            name: "child".into(),
            ..root.clone()
        };
        store.create_session(child.clone()).await.unwrap();
        store
            .send_bot_task(
                child.selected_branch_id,
                ItemId::new(),
                Input::user("do work"),
                Reference::Invocation {
                    target: ash_core::InvocationRef {
                        session_id: root.id,
                        turn_id: request_turn.id,
                        tool_item_id: ItemId::new(),
                    },
                },
                origin.id,
            )
            .await
            .unwrap();
        let success = TurnResult::Stopped(ash_core::StopReason::EndTurn);
        store
            .finish_execution(request_turn.id, success.clone(), Usage::default())
            .await
            .unwrap();
        let (_, child_turn) = claim(&store, child.selected_branch_id).await;
        assistant_text(&store, &child_turn, &["child private output"]).await;
        let (_, report) = store
            .finish_execution(child_turn.id, success.clone(), Usage::default())
            .await
            .unwrap();
        assert!(store.list_deliveries(None).await.unwrap().is_empty());
        let (first, report_turn) = claim(&store, root.selected_branch_id).await;
        assert_eq!(first.id, report.unwrap().id);
        assistant_text(&store, &report_turn, &["root final response"]).await;
        store
            .finish_execution(report_turn.id, success.clone(), Usage::default())
            .await
            .unwrap();
        store
            .send_mode(
                root.selected_branch_id,
                ItemId::new(),
                Input::user("web note"),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        let (_, web_turn) = claim(&store, root.selected_branch_id).await;
        assistant_text(&store, &web_turn, &["web only"]).await;
        store
            .finish_execution(web_turn.id, success, Usage::default())
            .await
            .unwrap();
        let deliveries = store.list_deliveries(None).await.unwrap();
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].input_id, origin.id);
        assert_eq!(deliveries[0].text, "root final response");
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn failed_cancelled_truncated_and_blank_turns_do_not_enqueue_replies() {
        let (_dir, store, session, channel) = fixture().await;
        for (index, (result, text)) in [
            (TurnResult::Failed("failure".into()), "failed"),
            (TurnResult::Cancelled, "cancelled"),
            (TurnResult::Truncated, "truncated"),
            (
                TurnResult::Stopped(ash_core::StopReason::MaxTokens),
                "max tokens",
            ),
            (TurnResult::Stopped(ash_core::StopReason::EndTurn), " \t"),
        ]
        .into_iter()
        .enumerate()
        {
            store
                .receive_channel(
                    channel.id.clone(),
                    incoming(&index.to_string(), "alice", "hello"),
                )
                .await
                .unwrap();
            let (_, turn) = claim(&store, session.selected_branch_id).await;
            assistant_text(&store, &turn, &["draft", text]).await;
            store
                .finish_execution(turn.id, result, Usage::default())
                .await
                .unwrap();
            assert!(store.claim_delivery().await.unwrap().is_none());
        }
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn delivery_pages_reach_old_failures_and_preserve_channel_serialization() {
        let (_dir, store, session, channel) = fixture().await;
        let (origin, _) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "reply"))
            .await
            .unwrap();
        claim(&store, item_branch(&store, &origin).await).await;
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
        claim(&store, item_branch(&store, &input).await).await;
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
        store.save_channel(saved.clone()).await.unwrap();
        store.close().await.unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        assert_eq!(store.channel("local".into()).await.unwrap(), saved);
        assert_eq!(store.bots().await.unwrap().len(), 1);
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
                .create_bot(other.clone(), true, creation(&other), directory(&other))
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
            project_id: ProjectId::new(),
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
            .create_bot(bot.clone(), true, creation(&bot), directory(&bot))
            .await
            .unwrap();
        assert_eq!(
            store.bot(id).await.unwrap().0.title.as_deref(),
            Some("Coordinator UI")
        );
        store
            .create_bot(bot.clone(), true, creation(&bot), directory(&bot))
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
            .update_bot(updated, false, session.revision, None, vec![])
            .await
            .unwrap();
        let current = store.bot(session.id).await.unwrap();
        let mut re_resolved = session.clone();
        re_resolved.config = AgentConfig::new(ModelId::new("p/new-default"), None, None);
        store
            .create_bot(re_resolved, true, request.clone(), directory(&session))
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
                .create_bot(session.clone(), true, explicit_model, directory(&session))
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        let mut different_enabled = request.clone();
        different_enabled.config.enabled = false;
        assert!(matches!(
            store
                .create_bot(
                    session.clone(),
                    false,
                    different_enabled,
                    directory(&session)
                )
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
                .update_bot(session.clone(), true, session.revision, None, vec![])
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
        assert_eq!(recovered.revision, resumed.revision);
        assert_eq!(store.bot_enabled(session.id).await.unwrap(), Some(true));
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
            .update_bot(session.clone(), false, revision, None, vec![])
            .await
            .unwrap();
        let (updated, enabled) = store.bot(session.id).await.unwrap();
        assert!(!enabled);
        assert_eq!(updated.title.as_deref(), Some("Coordinator"));
        assert_eq!(updated.config.model, ModelId::new("p/other"));
        assert_eq!(updated.revision, revision + 1);
        assert!(matches!(
            store
                .update_bot(session.clone(), true, revision, None, vec![])
                .await,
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
        assert_eq!(message.id, receipt(&message).input_item_id);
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
        assert_eq!(
            item_branch(&store, &replay).await,
            item_branch(&store, &first).await
        );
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
        store.save_channel(disabled).await.unwrap();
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
        let (_, execution) = claim(&store, item_branch(&store, &old).await).await;
        store
            .finish_execution(execution.id, TurnResult::Yielded, Usage::default())
            .await
            .unwrap();
        let old = store.item(old.id).await.unwrap();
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
        assert!(matches!(
            store.turn(new.turn_id).await.unwrap().state,
            TurnState::Pending { .. }
        ));
        assert_eq!(*store.item(old.id).await.unwrap(), *old);
        assert!(matches!(
            store
                .enqueue_reply(session.id, "late-reply".into(), old.id, "old answer".into())
                .await,
            Err(AshError::App(AppError::NotFound))
        ));
        let (replay, fresh) = store.receive_channel(channel.id, input).await.unwrap();
        assert!(!fresh);
        assert_eq!(replay.id, new.id);
        claim(&store, item_branch(&store, &new).await).await;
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
        assert_eq!(store.item(old.id).await.unwrap().session_id, session.id);
        assert_eq!(
            store.inbox(other.selected_branch_id).await.unwrap().len(),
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
            .inbox(session.selected_branch_id)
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
            store.inbox(session.selected_branch_id).await.unwrap().len(),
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
        let (_, execution) = claim(&store, item_branch(&store, &origin).await).await;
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
        let task_id = ItemId::new();
        let source = Reference::Invocation {
            target: ash_core::InvocationRef {
                session_id: session.id,
                turn_id: execution.id,
                tool_item_id: ItemId::new(),
            },
        };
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
        let (child_input, child_execution) = claim(&store, child.selected_branch_id).await;
        assert_eq!(child_input.id, task.id);
        let (user_input, _) = store
            .send_mode(
                child.selected_branch_id,
                ItemId::new(),
                Input::user("unrelated"),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        assert!(matches!(
            store.associate_bot_task(user_input.id, origin.id).await,
            Err(AshError::App(AppError::Conflict))
        ));
        let forged_source = Reference::Item {
            target: ash_core::ItemRef {
                session_id: session.id,
                item_id: user_input.id,
                content_index: None,
            },
        };
        let (forged, _) = store
            .send_mode(
                child.selected_branch_id,
                ItemId::new(),
                Input::user("forged source"),
                Some(forged_source),
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        assert!(matches!(
            store.associate_bot_task(forged.id, origin.id).await,
            Err(AshError::App(AppError::Conflict))
        ));
        let forged_invocation = Reference::Invocation {
            target: ash_core::InvocationRef {
                session_id: session.id,
                turn_id: user_input.turn_id,
                tool_item_id: ItemId::new(),
            },
        };
        let (forged_tool, _) = store
            .send_mode(
                child.selected_branch_id,
                ItemId::new(),
                Input::user("forged invocation"),
                Some(forged_invocation),
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        assert!(matches!(
            store.associate_bot_task(forged_tool.id, origin.id).await,
            Err(AshError::App(AppError::Conflict))
        ));
        let (inject, _) = store
            .send_mode(
                child.selected_branch_id,
                ItemId::new(),
                Input::user("progress only"),
                Some(Reference::Item {
                    target: ash_core::ItemRef {
                        session_id: session.id,
                        item_id: origin.id,
                        content_index: None,
                    },
                }),
                None,
                InputMode::Inject,
            )
            .await
            .unwrap();
        assert!(matches!(
            store.associate_bot_task(inject.id, origin.id).await,
            Err(AshError::App(AppError::Conflict))
        ));
        let (host_task, _) = store
            .send_bot_task(
                child.selected_branch_id,
                ItemId::new(),
                Input::user("host task"),
                Reference::Item {
                    target: ash_core::ItemRef {
                        session_id: session.id,
                        item_id: origin.id,
                        content_index: None,
                    },
                },
                origin.id,
            )
            .await
            .unwrap();
        store
            .associate_bot_task(host_task.id, origin.id)
            .await
            .unwrap();
        let injected = ItemId::new();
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
        store
            .confirm(
                child_execution.id,
                transactions::Confirmation {
                    expected_next_position: 1,
                    items: vec![],
                    consume: vec![injected],
                    accept_initial: false,
                    usage: Usage::default(),
                },
                Default::default(),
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
        let (_, bot_execution) = claim(&store, item_branch(&store, &origin).await).await;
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
                ItemId::new(),
                Input::user("do work"),
                Reference::Invocation {
                    target: ash_core::InvocationRef {
                        session_id: session.id,
                        turn_id: bot_execution.id,
                        tool_item_id: ItemId::new(),
                    },
                },
                origin.id,
            )
            .await
            .unwrap();
        let (_, child_execution) = claim(&store, child.selected_branch_id).await;
        store
            .finish_execution(child_execution.id, TurnResult::Yielded, Usage::default())
            .await
            .unwrap();
        let report = store
            .inbox(session.selected_branch_id)
            .await
            .unwrap()
            .into_iter()
            .find(|item| {
                matches!(
                    &item.body,
                    ItemBody::Message {
                        source: MessageSource::AgentFinished { .. },
                        ..
                    }
                )
            })
            .unwrap();
        assert!(
            matches!(&report.body, ItemBody::Message { submission: Some(submission), .. } if submission.original_mode == InputMode::Followup)
        );
        let ItemBody::Message { content, .. } = &report.body else {
            panic!("expected message")
        };
        let text: String = content
            .iter()
            .filter_map(|part| match part {
                MessageContent::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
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
        let (_, execution) = store
            .claim_authorized(
                session.selected_branch_id,
                super::super::StartPermission::Queued,
            )
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            store
                .enqueue_reply(
                    session.id,
                    "tool-part".into(),
                    origin.id,
                    "unaccepted".into()
                )
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        accept_initial(&store, &execution).await;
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
        claim(&store, item_branch(&store, &origin).await).await;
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
        assert_eq!(store.bot_enabled(session.id).await.unwrap(), Some(true));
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
        claim(&store, item_branch(&store, &origin).await).await;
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
        claim(&store, item_branch(&store, &origin).await).await;
        let pending = store
            .enqueue_reply(session.id, "part-1".into(), origin.id, "one".into())
            .await
            .unwrap();
        let revision = store.session(session.id).await.unwrap().revision;
        store
            .update_bot(session.clone(), false, revision, None, vec![])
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
        store
            .update_bot(session, true, revision + 1, None, vec![])
            .await
            .unwrap();
        assert_eq!(
            store.claim_delivery().await.unwrap().unwrap().0.id,
            pending.id
        );
        store.close().await.unwrap();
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
    async fn direct_credentials_rotate_atomically_for_shared_accounts_and_survive_restart() {
        let (dir, store, template, mut channel) = fixture().await;
        store.delete_channel(channel.id.clone()).await.unwrap();
        channel.transport = ChannelTransport::Qq {
            app_id: "app".into(),
        };
        channel.conversation = "c2c:one".into();
        store.save_channel(channel.clone()).await.unwrap();
        let account = "qq:app";
        assert!(store
            .channel_credential(account.into())
            .await
            .unwrap()
            .is_none());
        store
            .save_channel_with_credential(channel.clone(), Some("test-first".into()))
            .await
            .unwrap();
        assert_eq!(store.channel(channel.id.clone()).await.unwrap(), channel);
        let original = store.channel_credential_versions().await.unwrap();
        store
            .save_channel_with_credential(channel.clone(), Some("test-first".into()))
            .await
            .unwrap();
        assert_eq!(store.channel_credential_versions().await.unwrap(), original);

        let mut second = channel.clone();
        second.id = "second-qq".into();
        second.bot_id = create_route_bot(&store, &template).await.id;
        assert!(matches!(
            store
                .save_channel_with_credential(second.clone(), Some("test-rejected".into()))
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        assert_eq!(store.channel_credential_versions().await.unwrap(), original);
        second.conversation = "c2c:two".into();
        store.save_channel(second.clone()).await.unwrap();
        store
            .save_channel_with_credential(second.clone(), Some("test-second".into()))
            .await
            .unwrap();
        assert_ne!(store.channel_credential_versions().await.unwrap(), original);
        store.close().await.unwrap();

        let store = Store::open(dir.path()).await.unwrap();
        assert_eq!(
            store
                .channel_credential(account.into())
                .await
                .unwrap()
                .unwrap()
                .expose_secret(),
            "test-second"
        );
        store.delete_channel(channel.id).await.unwrap();
        assert!(store
            .channel_credential(account.into())
            .await
            .unwrap()
            .is_some());
        store.delete_channel(second.id).await.unwrap();
        assert!(store
            .channel_credential(account.into())
            .await
            .unwrap()
            .is_some());
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn legacy_feishu_webhook_configuration_is_not_loaded() {
        let (_dir, store, _, mut channel) = fixture().await;
        channel.transport = ChannelTransport::Feishu {
            app_id: "cli_example".into(),
        };
        let mut legacy = serde_json::to_value(&channel).unwrap();
        legacy["transport"]["verification_token_env"] = "FEISHU_VERIFY".into();
        legacy["transport"]["bot_open_id"] = "ou_bot".into();
        assert!(serde_json::from_value::<ChannelConfiguration>(legacy.clone()).is_err());
        let id = channel.id.clone();
        store
            .call(move |c| {
                c.execute(
                    "UPDATE channels SET config=?1 WHERE id=?2",
                    params![legacy.to_string(), id],
                )
                .map_err(db)?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(store.channel(channel.id).await.is_err());
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn channel_route_identity_is_immutable_and_enabled_routes_cannot_overlap() {
        let (_dir, store, session, channel) = fixture().await;
        let mut transport_changed = channel.clone();
        transport_changed.transport = ChannelTransport::Feishu {
            app_id: "app".into(),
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
        store.save_channel(second_route).await.unwrap();

        let mut weixin = channel;
        weixin.id = "weixin-1".into();
        weixin.bot_id = create_route_bot(&store, &session).await.id;
        weixin.transport = ChannelTransport::Weixin {
            bot_id: "account-1".into(),
        };
        store.save_channel(weixin.clone()).await.unwrap();
        let mut shared = weixin;
        shared.id = "weixin-shared".into();
        shared.bot_id = create_route_bot(&store, &session).await.id;
        shared.conversation = "conversation-2".into();
        store.save_channel(shared).await.unwrap();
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
        claim(&store, item_branch(&store, &origin).await).await;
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
        };
        qq.conversation = "c2c:user-openid".into();
        store.save_channel(qq.clone()).await.unwrap();
        let mut inbound = incoming("q1", "alice", "hello");
        inbound.conversation = "c2c:user-openid".into();
        let (origin, _) = store.receive_channel(qq.id.clone(), inbound).await.unwrap();
        claim(&store, item_branch(&store, &origin).await).await;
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
    async fn recovery_leaves_enabled_bot_pending_deliveries_claimable() {
        let (dir, store, session, channel) = fixture().await;
        let (origin, _) = store
            .receive_channel(channel.id.clone(), incoming("e1", "alice", "reply"))
            .await
            .unwrap();
        claim(&store, item_branch(&store, &origin).await).await;
        let pending = store
            .enqueue_reply(session.id, "part-1".into(), origin.id, "one".into())
            .await
            .unwrap();
        store.close().await.unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        assert_eq!(store.bot_enabled(session.id).await.unwrap(), Some(true));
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
            assert!(
                error.contains(&format!(
                    "unsupported database schema {version}; see MIGRATING.md"
                )),
                "{error}"
            );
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
