//! Schema 4 adds the inbox anchor. Schema 3 context rows need no rewrite.
use ash_core::ContextRecord;
use rusqlite::{Connection, Error};
use serde::Deserialize;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    #[serde(rename = "execution")]
    _execution: Uuid,
    at: Anchor,
    effect: Effect,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Anchor {
    Initial { claimed_position: String },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Effect {
    Baseline {
        values: Vec<ContextRecord>,
        system: String,
    },
    Updates {
        updates: Vec<ContextRecord>,
        reset_continuation: bool,
    },
}

pub(super) fn upgrade(c: &Connection) -> rusqlite::Result<()> {
    let mut stmt =
        c.prepare("SELECT position,visibility,preview,body FROM items WHERE kind='context'")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let field = |column| row.get_ref(column);
        let position: i64 = row.get(0)?;
        let visibility = field(1)?.as_str().map_err(|_| Error::InvalidQuery)?;
        let has_preview = field(2)?.data_type() != rusqlite::types::Type::Null;
        let raw = field(3)?.as_str().map_err(|_| Error::InvalidQuery)?;
        if raw.len() > 512 * 1024 {
            return Err(Error::InvalidQuery);
        }
        let body: Body = serde_json::from_str(raw).map_err(|_| Error::InvalidQuery)?;
        let Anchor::Initial { claimed_position } = body.at;
        let claimed: i64 = claimed_position.parse().map_err(|_| Error::InvalidQuery)?;
        let distance = position.checked_sub(claimed).ok_or(Error::InvalidQuery)?;
        if claimed <= 0 || claimed.to_string() != claimed_position || !(1..=4).contains(&distance) {
            return Err(Error::InvalidQuery);
        }
        let records = match body.effect {
            Effect::Baseline { values, system }
                if visibility == "private"
                    && !has_preview
                    && distance == 1
                    && !system.is_empty() =>
            {
                values
            }
            Effect::Updates {
                updates,
                reset_continuation: false,
            } if visibility == "public" && has_preview => updates,
            _ => return Err(Error::InvalidQuery),
        };
        if !(1..=16).contains(&records.len()) {
            return Err(Error::InvalidQuery);
        }
    }
    Ok(())
}
