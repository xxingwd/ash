//! Schema 5 widens the allowed post-acceptance anchors without rewriting history.
use ash_core::ContextRecord;
use rusqlite::{Connection, Error};
use serde::Deserialize;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inbox {
    execution: Uuid,
    at: Anchor,
    effect: Effect,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Anchor {
    Inbox { received_mark_position: String },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Effect {
    Updates {
        updates: Vec<ContextRecord>,
        #[serde(rename = "reset_continuation")]
        _reset_continuation: bool,
    },
}

pub(super) fn upgrade(c: &Connection) -> rusqlite::Result<()> {
    let mut stmt = c.prepare(
        "SELECT i.position,i.body,m.execution_id
         FROM items i LEFT JOIN branch_marks m
           ON m.branch_id=i.branch_id AND m.position=i.position-1 AND m.kind='inputs_received'
           AND i.visibility='public' AND i.preview IS NOT NULL AND i.provider IS NULL
         WHERE i.kind='context' AND json_extract(i.body,'$.at.kind') IS NOT 'initial'",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let position: i64 = row.get(0)?;
        let receipt: String = row.get(2)?;
        let raw = row.get_ref(1)?.as_str().map_err(|_| Error::InvalidQuery)?;
        if position <= 1 || raw.len() > 512 * 1024 {
            return Err(Error::InvalidQuery);
        }
        let inbox: Inbox = serde_json::from_str(raw).map_err(|_| Error::InvalidQuery)?;
        let Anchor::Inbox {
            received_mark_position,
        } = inbox.at;
        let Effect::Updates { updates, .. } = inbox.effect;
        if received_mark_position != (position - 1).to_string()
            || inbox.execution.to_string() != receipt
            || !(1..=16).contains(&updates.len())
        {
            return Err(Error::InvalidQuery);
        }
    }
    Ok(())
}
