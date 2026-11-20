//! Raw Bot and channel rows, read without recovery or side effects.
use super::{db, decode, encode, id, integer, natural, optional_id, query, Result};
use crate::bot_migration::{
    Bot, Bots, Channel, ChannelInput, Cursor, Delivery, Grant, SourceBots, TargetBots, Task,
    Workspace,
};
use ash_core::{ItemId, MessageId};
use rusqlite::{params, Connection, Transaction};
use std::str::FromStr;

fn rows<I: FromStr>(c: &Connection) -> Result<Bots<I>>
where
    I::Err: std::error::Error + Send + Sync + 'static,
{
    Ok(Bots {
        bots: query(c, "SELECT * FROM bots ORDER BY session_id", [], |r| {
            Ok(Bot {
                session_id: id(r, "session_id")?,
                enabled: r.get("enabled")?,
                creation_spec: decode(r.get("creation_spec")?)?,
                model_override: r.get("model_override")?,
            })
        })?,
        workspaces: query(
            c,
            "SELECT * FROM bot_workspaces ORDER BY project_id",
            [],
            |r| {
                Ok(Workspace {
                    project_id: id(r, "project_id")?,
                    bot_id: optional_id(r, "bot_id")?,
                })
            },
        )?,
        allowed_projects: query(
            c,
            "SELECT * FROM bot_allowed_projects ORDER BY bot_id,project_id",
            [],
            |r| {
                Ok(Grant {
                    bot_id: id(r, "bot_id")?,
                    project_id: id(r, "project_id")?,
                })
            },
        )?,
        channels: query(c, "SELECT * FROM channels ORDER BY id", [], |r| {
            Ok(Channel {
                id: r.get("id")?,
                bot_id: id(r, "bot_id")?,
                config: decode(r.get("config")?)?,
                enabled: r.get("enabled")?,
            })
        })?,
        inputs: query(
            c,
            "SELECT * FROM channel_inputs ORDER BY input_id",
            [],
            |r| {
                Ok(ChannelInput {
                    input_id: id(r, "input_id")?,
                    channel_id: r.get("channel_id")?,
                    external_id: r.get("external_id")?,
                    sender: r.get("sender")?,
                    conversation: r.get("conversation")?,
                    reply_context: r.get("reply_context")?,
                })
            },
        )?,
        tasks: query(
            c,
            "SELECT * FROM bot_tasks ORDER BY task_input_id",
            [],
            |r| {
                Ok(Task {
                    task_input_id: id(r, "task_input_id")?,
                    channel_input_id: id(r, "channel_input_id")?,
                })
            },
        )?,
        deliveries: query(c, "SELECT * FROM channel_deliveries ORDER BY id", [], |r| {
            Ok(Delivery {
                id: r.get("id")?,
                channel_id: r.get("channel_id")?,
                input_id: id(r, "input_id")?,
                external_id: r.get("external_id")?,
                conversation: r.get("conversation")?,
                reply_context: r.get("reply_context")?,
                sequence: natural(r, "sequence")?,
                text: r.get("text")?,
                state: r.get("state")?,
                attempts: natural(r, "attempts")?,
                receipt: r.get("receipt")?,
                error: r.get("error")?,
                created_at: r.get("created_at")?,
                updated_at: r.get("updated_at")?,
            })
        })?,
        cursors: query(
            c,
            "SELECT * FROM channel_cursors ORDER BY account_id",
            [],
            |r| {
                Ok(Cursor {
                    account_id: r.get("account_id")?,
                    cursor: r.get("cursor")?,
                })
            },
        )?,
    })
}
pub(crate) fn read(c: &Connection) -> Result<SourceBots> {
    rows::<MessageId>(c)
}
pub(crate) fn read_target(c: &Connection) -> Result<TargetBots> {
    rows::<ItemId>(c)
}
pub(crate) fn write(tx: &Transaction<'_>, data: &TargetBots) -> Result<()> {
    for b in &data.bots {
        tx.execute(
            "INSERT INTO bots(session_id,enabled,creation_spec,model_override) VALUES(?1,?2,?3,?4)",
            params![
                b.session_id.to_string(),
                b.enabled,
                encode(&b.creation_spec)?,
                b.model_override
            ],
        )
        .map_err(db)?;
    }
    for w in &data.workspaces {
        tx.execute(
            "INSERT INTO bot_workspaces(project_id,bot_id) VALUES(?1,?2)",
            params![w.project_id.to_string(), w.bot_id.map(|id| id.to_string())],
        )
        .map_err(db)?;
    }
    for g in &data.allowed_projects {
        tx.execute(
            "INSERT INTO bot_allowed_projects(bot_id,project_id) VALUES(?1,?2)",
            params![g.bot_id.to_string(), g.project_id.to_string()],
        )
        .map_err(db)?;
    }
    for c in &data.channels {
        tx.execute(
            "INSERT INTO channels(id,bot_id,config,enabled) VALUES(?1,?2,?3,?4)",
            params![c.id, c.bot_id.to_string(), encode(&c.config)?, c.enabled],
        )
        .map_err(db)?;
    }
    for i in &data.inputs {
        tx.execute("INSERT INTO channel_inputs(input_id,channel_id,external_id,sender,conversation,reply_context) VALUES(?1,?2,?3,?4,?5,?6)",params![i.input_id.to_string(),i.channel_id,i.external_id,i.sender,i.conversation,i.reply_context]).map_err(db)?;
    }
    for t in &data.tasks {
        tx.execute(
            "INSERT INTO bot_tasks(task_input_id,channel_input_id) VALUES(?1,?2)",
            params![t.task_input_id.to_string(), t.channel_input_id.to_string()],
        )
        .map_err(db)?;
    }
    for d in &data.deliveries {
        tx.execute("INSERT INTO channel_deliveries(id,channel_id,input_id,external_id,conversation,reply_context,sequence,text,state,attempts,receipt,error,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",params![d.id,d.channel_id,d.input_id.to_string(),d.external_id,d.conversation,d.reply_context,integer(d.sequence)?,d.text,d.state,integer(d.attempts)?,d.receipt,d.error,d.created_at,d.updated_at]).map_err(db)?;
    }
    for c in &data.cursors {
        tx.execute(
            "INSERT INTO channel_cursors(account_id,cursor) VALUES(?1,?2)",
            params![c.account_id, c.cursor],
        )
        .map_err(db)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ProjectId, SessionId};

    #[test]
    fn target_sql_round_trips_all_rows_without_recovering_delivery() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON; CREATE TABLE sessions(id TEXT PRIMARY KEY); CREATE TABLE projects(id TEXT PRIMARY KEY); CREATE TABLE items(id TEXT PRIMARY KEY);").unwrap();
        db.execute_batch(include_str!("../bot_turn_storage.sql"))
            .unwrap();
        let bot = SessionId::new();
        let project = ProjectId::new();
        let input = ItemId::new();
        let task = ItemId::new();
        db.execute("INSERT INTO sessions VALUES(?1)", [bot.to_string()])
            .unwrap();
        db.execute("INSERT INTO projects VALUES(?1)", [project.to_string()])
            .unwrap();
        for id in [input, task] {
            db.execute("INSERT INTO items VALUES(?1)", [id.to_string()])
                .unwrap();
        }
        let facts = TargetBots {
            bots: vec![Bot {
                session_id: bot,
                enabled: false,
                creation_spec: serde_json::json!({"fingerprint":"opaque"}),
                model_override: Some("model".into()),
            }],
            workspaces: vec![Workspace {
                project_id: project,
                bot_id: Some(bot),
            }],
            allowed_projects: vec![Grant {
                bot_id: bot,
                project_id: project,
            }],
            channels: vec![Channel {
                id: "channel".into(),
                bot_id: bot,
                config: serde_json::json!({"token":"private"}),
                enabled: false,
            }],
            inputs: vec![ChannelInput {
                input_id: input,
                channel_id: "channel".into(),
                external_id: "external".into(),
                sender: "sender".into(),
                conversation: "room".into(),
                reply_context: Some("reply".into()),
            }],
            tasks: vec![Task {
                task_input_id: task,
                channel_input_id: input,
            }],
            deliveries: vec![Delivery {
                id: "delivery".into(),
                channel_id: "channel".into(),
                input_id: input,
                external_id: "external".into(),
                conversation: "room".into(),
                reply_context: Some("reply".into()),
                sequence: 1,
                text: "body".into(),
                state: "sending".into(),
                attempts: 7,
                receipt: None,
                error: None,
                created_at: "created".into(),
                updated_at: "updated".into(),
            }],
            cursors: vec![Cursor {
                account_id: "account".into(),
                cursor: "opaque".into(),
            }],
        };
        let tx = db.transaction().unwrap();
        write(&tx, &facts).unwrap();
        tx.commit().unwrap();
        assert_eq!(read_target(&db).unwrap(), facts);
    }
}
