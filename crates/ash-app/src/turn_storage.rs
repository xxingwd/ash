//! Current Turn/Item row codecs.
use crate::storage::{db, decode, encode, id, integer, natural, query, Result};
use ash_core::{
    Content, Item, ItemBody, ItemId, MessageContent, ToolProgress, Turn, TurnBranch, TurnId,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::{collections::HashMap, sync::Arc};

fn images(body: &mut ItemBody) -> impl Iterator<Item = (usize, &mut Arc<[u8]>)> {
    let (messages, attachments) = match body {
        ItemBody::Message { content, .. } => (Some(content), None),
        ItemBody::Tool {
            progress: ToolProgress::Finished {
                result: Ok(output), ..
            },
            ..
        } => (None, Some(&mut output.attachments)),
        _ => (None, None),
    };
    messages
        .into_iter()
        .flat_map(|content| {
            content
                .iter_mut()
                .enumerate()
                .filter_map(|(index, content)| match content {
                    MessageContent::Image { data, .. } => Some((index, data)),
                    _ => None,
                })
        })
        .chain(attachments.into_iter().flat_map(|content| {
            content
                .iter_mut()
                .enumerate()
                .filter_map(|(index, content)| match content {
                    Content::Image { data, .. } => Some((index, data)),
                    _ => None,
                })
        }))
}

pub(super) fn insert_item(c: &Connection, item: &Item) -> Result<()> {
    let mut body = item.body.clone();
    let data: Vec<_> = images(&mut body)
        .map(|(index, data)| (index, std::mem::take(data)))
        .collect();
    c.execute(
        "INSERT INTO items(id,session_id,turn_id,position,body,provider) VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            item.id.to_string(),
            item.session_id.to_string(),
            item.turn_id.to_string(),
            integer(item.position)?,
            encode(&body)?,
            item.provider.as_ref().map(encode).transpose()?
        ],
    )
    .map_err(db)?;
    for (index, bytes) in data {
        c.execute(
            "INSERT INTO item_images(item_id,content_index,data) VALUES(?1,?2,?3)",
            params![item.id.to_string(), index as i64, bytes.as_ref()],
        )
        .map_err(db)?;
    }
    Ok(())
}

pub(super) fn turn_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Turn> {
    Ok(Turn {
        id: id(row, "id")?,
        session_id: id(row, "session_id")?,
        branch_id: id(row, "branch_id")?,
        created_at: row.get("created_at")?,
        state: decode(row.get("state")?)?,
    })
}

pub(super) fn branch_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TurnBranch> {
    Ok(TurnBranch {
        id: id(row, "id")?,
        session_id: id(row, "session_id")?,
        fork: row
            .get::<_, Option<String>>("fork")?
            .map(decode)
            .transpose()?,
        head: row
            .get::<_, Option<String>>("head")?
            .map(decode)
            .transpose()?,
        request: decode(row.get("request")?)?,
        provider_floor: row
            .get::<_, Option<String>>("provider_floor")?
            .map(decode)
            .transpose()?,
        next_queue: ash_core::QueueOrder(natural(row, "next_queue")?),
    })
}

fn item_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    Ok(Item {
        id: id(row, "id")?,
        session_id: id(row, "session_id")?,
        turn_id: id(row, "turn_id")?,
        position: natural(row, "position")?,
        body: decode(row.get("body")?)?,
        provider: row
            .get::<_, Option<String>>("provider")?
            .map(decode)
            .transpose()?,
    })
}

pub(super) fn read_item(c: &Connection, id: ItemId) -> Result<Item> {
    let item = c
        .query_row(
            "SELECT * FROM items WHERE id=?1",
            [id.to_string()],
            item_row,
        )
        .optional()
        .map_err(db)?
        .ok_or(ash_core::AppError::NotFound)?;
    load_item_images(c, item)
}

pub(super) fn read_initial_item(c: &Connection, turn: TurnId) -> Result<Item> {
    let item = c
        .query_row(
            "SELECT * FROM items WHERE turn_id=?1 AND position=0",
            [turn.to_string()],
            item_row,
        )
        .optional()
        .map_err(db)?
        .ok_or(ash_core::AppError::Conflict)?;
    load_item_images(c, item)
}

fn load_item_images(c: &Connection, mut item: Item) -> Result<Item> {
    let mut bytes: HashMap<u64, Arc<[u8]>> = query(
        c,
        "SELECT content_index,data FROM item_images WHERE item_id=?1",
        [item.id.to_string()],
        |row| {
            Ok((
                natural(row, "content_index")?,
                Arc::from(row.get::<_, Vec<u8>>("data")?),
            ))
        },
    )?
    .into_iter()
    .collect();
    for (index, data) in images(&mut item.body) {
        if !data.is_empty() {
            return Err(db("target image bytes duplicated in JSON"));
        }
        *data = bytes
            .remove(&(index as u64))
            .ok_or_else(|| db("missing target image content"))?;
    }
    if !bytes.is_empty() {
        return Err(db("unexpected target image content"));
    }
    Ok(item)
}
