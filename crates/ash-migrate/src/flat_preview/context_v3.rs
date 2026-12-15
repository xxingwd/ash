//! Convert the frozen v2 single workspace observation, never from live files.
use ash_core::{ContextRecord, ContextUpdate};
use rusqlite::{params, Connection, Error, OptionalExtension};
use serde::Deserialize;
use std::path::Path;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    execution: Uuid,
    update: ContextRecord,
}

pub(super) fn upgrade(c: &Connection) -> rusqlite::Result<()> {
    let mut select = c.prepare(
        "SELECT observation.session_id,observation.branch_id,observation.position,
                observation.visibility,observation.provider,observation.body,
                input.kind='message' AND input.visibility='public' AND input.provider IS NULL
                  AND json_extract(input.body,'$.source') IN ('user','agent','agent_finished','scheduled_task')
                  AND json_extract(input.body,'$.submission.original_branch_id')=input.branch_id
         FROM items observation LEFT JOIN items input ON input.session_id=observation.session_id
           AND input.branch_id=observation.branch_id AND input.position=observation.position-1
         WHERE observation.kind='context'",
    )?;
    let mut mark = c.prepare(
        "SELECT position,kind,execution_id,result FROM branch_marks
         WHERE branch_id=?1 AND position>?2 ORDER BY position LIMIT 1",
    )?;
    let mut active = c.prepare(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND execution_branch_id=?2 AND execution_id=?3)",
    )?;
    let mut rows = select.query([])?;
    let mut has_observations = false;
    while let Some(row) = rows.next()? {
        has_observations = true;
        let session: String = row.get(0)?;
        let branch: String = row.get(1)?;
        let at: i64 = row.get::<_, Option<i64>>(2)?.ok_or(Error::InvalidQuery)?;
        let visible: String = row.get(3)?;
        let provider: Option<String> = row.get(4)?;
        let valid_input: Option<bool> = row.get(6)?;
        let body = row.get_ref(5)?.as_str().map_err(|_| Error::InvalidQuery)?;
        if at <= 1 || visible != "public" || provider.is_some() || valid_input != Some(true) {
            return Err(Error::InvalidQuery);
        }
        let observation = decode(body)?;
        let execution = observation.execution.to_string();
        let boundary: Option<(i64, String, String, Option<String>)> = mark
            .query_row(params![branch, at], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .optional()?;
        let proven = match boundary {
            Some((position, kind, id, _)) if kind == "input_accepted" => {
                at.checked_add(1) == Some(position) && id == execution
            }
            Some((_, kind, id, result)) if kind == "closed" => {
                id == execution
                    && matches!(
                        result.as_deref(),
                        Some(
                            "cancelled"
                                | "interrupted"
                                | "timeout"
                                | "provider_unavailable"
                                | "execution_failed"
                        )
                    )
            }
            None => active.query_row(params![session, branch, execution], |r| r.get(0))?,
            _ => false,
        };
        if !proven {
            return Err(Error::InvalidQuery);
        }
    }
    if !has_observations {
        return Ok(());
    }
    drop(rows);
    drop(select);
    let guard: String = c.query_row(
        "SELECT sql FROM sqlite_schema WHERE type='trigger' AND name='item_update' AND tbl_name='items'",
        [],
        |row| row.get(0),
    )?;
    // The caller owns the candidate transaction. Preserve the exact frozen trigger.
    c.execute_batch("DROP TRIGGER item_update")?;
    // Build the new envelope once all old associations are proven. The frozen
    // record, public preview, Item identity and owning position are unchanged.
    c.execute(
        "UPDATE items SET body=json_object(
             'execution',json_extract(body,'$.execution'),
             'at',json_object('kind','initial','claimed_position',CAST(position-1 AS TEXT)),
             'effect',json_object('kind','updates','updates',json_array(json_extract(body,'$.update')),
                                  'reset_continuation',json('false')))
         WHERE kind='context'",
        [],
    )?;
    c.execute_batch(&guard)
}

fn decode(body: &str) -> rusqlite::Result<Observation> {
    // Frozen v2 size and workspace-only source limits.
    if body.len() > 18 * (16 * 1024 + 4 * 1024) + 2048 {
        return Err(Error::InvalidQuery);
    }
    let observation: Observation = serde_json::from_str(body).map_err(|_| Error::InvalidQuery)?;
    let ContextUpdate::Instructions { files } = &observation.update.update else {
        return Err(Error::InvalidQuery);
    };
    match files.as_slice() {
        [] => Ok(observation),
        [file]
            if file.body.len() <= 16 * 1024
                && file.path.len() <= 4 * 1024
                && Path::new(&file.path).is_absolute()
                && Path::new(&file.path)
                    .file_name()
                    .is_some_and(|name| name == "AGENTS.md") =>
        {
            Ok(observation)
        }
        _ => Err(Error::InvalidQuery),
    }
}
