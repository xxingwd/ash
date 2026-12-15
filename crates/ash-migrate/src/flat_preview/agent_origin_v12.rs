//! Schema 12 adds invocation origins without rewriting v11 Item origins.
use rusqlite::{Connection, Error};
use serde_json::Value;
use uuid::Uuid;

pub(super) fn upgrade(c: &Connection) -> rusqlite::Result<()> {
    let mut stmt = c.prepare("SELECT body,preview FROM items WHERE kind='message'")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let body: String = row.get(0)?;
        let preview: Option<String> = row.get(1)?;
        let body: Value = serde_json::from_str(&body).map_err(|_| Error::InvalidQuery)?;
        let preview = preview
            .map(|raw| serde_json::from_str(&raw).map_err(|_| Error::InvalidQuery))
            .transpose()?;
        let body_origin = agent_origin(&body)?;
        let preview_origin = preview.as_ref().map(agent_origin).transpose()?.flatten();
        match (body_origin, preview_origin) {
            (Some(body), Some(preview)) if body == preview => validate_item_origin(body)?,
            (None, None) => {}
            _ => return Err(Error::InvalidQuery),
        }
    }
    Ok(())
}

fn agent_origin(value: &Value) -> Result<Option<&Value>, Error> {
    let Some(object) = value.as_object() else {
        return Ok(None);
    };
    if object.get("source").and_then(Value::as_str) != Some("agent") {
        return Ok(None);
    }
    object.get("origin").map(Some).ok_or(Error::InvalidQuery)
}

fn validate_item_origin(origin: &Value) -> Result<(), Error> {
    let origin = origin.as_object().ok_or(Error::InvalidQuery)?;
    if origin.len() != 2
        || origin.get("kind").and_then(Value::as_str) != Some("item")
        || origin.get("target").and_then(Value::as_object).is_none()
    {
        return Err(Error::InvalidQuery);
    }
    let target = origin["target"].as_object().ok_or(Error::InvalidQuery)?;
    if target.len() < 2
        || target.len() > 3
        || target
            .keys()
            .any(|key| !matches!(key.as_str(), "session_id" | "item_id" | "content_index"))
        || !valid_id(target.get("session_id"))
        || !valid_id(target.get("item_id"))
    {
        return Err(Error::InvalidQuery);
    }
    match target.get("content_index") {
        None | Some(Value::Null) => {}
        Some(value) if value.as_u64().is_some() => {}
        _ => return Err(Error::InvalidQuery),
    }
    Ok(())
}

fn valid_id(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|raw| Uuid::parse_str(raw).is_ok())
}
