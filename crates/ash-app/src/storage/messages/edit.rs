//! Editing a received input preserves an immutable prefix, not the entire execution.
use super::*;

pub(super) enum Target {
    Claimed {
        input: MessageId,
        parent: Option<MessageId>,
    },
    Consumed {
        execution: MessageId,
        parent: Option<MessageId>,
        receipt: PartId,
    },
}

impl Target {
    pub(super) fn message_id(&self) -> MessageId {
        match self {
            Self::Claimed { input, .. } => *input,
            Self::Consumed { execution, .. } => *execution,
        }
    }

    pub(super) fn parent_id(&self) -> Option<MessageId> {
        match self {
            Self::Claimed { parent, .. } | Self::Consumed { parent, .. } => *parent,
        }
    }
}

pub(super) fn target(c: &Connection, input: &Message) -> Result<Target> {
    if input.origin() != Some(&ash_core::InputOrigin::User) {
        return Err(AppError::Conflict.into());
    }
    match input.delivery() {
        Some(Delivery::Claimed { .. }) => Ok(Target::Claimed {
            input: input.id,
            parent: input.parent_id,
        }),
        Some(Delivery::Consumed { .. }) => {
            // A preserved prefix may reference the same canonical input as the original
            // execution. Find its receipt on this path, not its original delivery owner.
            let (selected, _) = selected(c, input.session_id)?;
            let head = branch(c, selected)?.head_message_id;
            let (execution, receipt) = c.query_row(
                "WITH RECURSIVE path(id,parent_id,depth) AS (
                    SELECT id,parent_id,depth FROM messages WHERE id=?1 AND session_id=?2
                    UNION ALL SELECT m.id,m.parent_id,m.depth FROM messages m JOIN path p ON m.id=p.parent_id
                ) SELECT p.message_id,p.id FROM path JOIN message_parts p ON p.message_id=path.id
                WHERE p.kind='received' AND EXISTS(
                    SELECT 1 FROM json_each(p.payload,'$.input_ids') WHERE value=?3
                ) ORDER BY path.depth DESC LIMIT 1",
                params![head.map(|id| id.to_string()), input.session_id.to_string(), input.id.to_string()],
                |row| Ok((id::<MessageId>(row,"message_id")?, id::<PartId>(row,"id")?)),
            ).optional().map_err(db)?.ok_or(AppError::Conflict)?;
            let message = message_header(c, execution)?;
            assistant_trigger(&message)?;
            Ok(Target::Consumed {
                execution,
                parent: message.parent_id,
                receipt,
            })
        }
        _ => Err(AppError::Conflict.into()),
    }
}

pub(super) fn preserve(
    c: &Transaction<'_>,
    target: Target,
    input: MessageId,
    branch: &mut Branch,
) -> Result<()> {
    let Target::Consumed {
        execution, receipt, ..
    } = target
    else {
        return Ok(());
    };
    let (depth, boundary): (i64, i64) = c
        .query_row(
            "SELECT m.depth,p.position FROM messages m JOIN message_parts p ON p.message_id=m.id
         WHERE m.id=?1 AND p.id=?2",
            params![execution.to_string(), receipt.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(db)?;
    let source = load_parts_through(c, vec![message_header(c, execution)?], Some(boundary))?
        .pop()
        .ok_or(AppError::NotFound)?;
    let Some(prefix) = preserved_prefix(source, input, branch.id)? else {
        return Ok(());
    };
    insert_message(c, &prefix, Some(depth))?;
    c.execute(
        "UPDATE branches SET head_message_id=?1 WHERE id=?2",
        params![prefix.id.to_string(), branch.id.to_string()],
    )
    .map_err(db)?;
    branch.head_message_id = Some(prefix.id);
    Ok(())
}

/// The source is already bounded by the receipt; no IO or historical mutation occurs here.
fn preserved_prefix(
    mut prefix: Message,
    input: MessageId,
    branch: BranchId,
) -> Result<Option<Message>> {
    let Some(Part {
        body: PartBody::Received { input_ids },
        ..
    }) = prefix.parts.last_mut()
    else {
        return Err(AppError::Conflict.into());
    };
    let before = input_ids
        .iter()
        .position(|id| *id == input)
        .ok_or(AppError::Conflict)?;
    input_ids.truncate(before);
    if input_ids.is_empty() {
        prefix.parts.pop();
    }
    if prefix.parts.is_empty() {
        return Ok(None);
    }
    let source = prefix.id;
    prefix.id = MessageId::new();
    prefix.branch_id = branch;
    let MessageState::Assistant {
        execution:
            MessageExecution::Finished {
                started_at,
                finished_at,
                usage,
                result,
            },
    } = &mut prefix.state
    else {
        return Err(AppError::Busy.into());
    };
    // Preserved history is not another invocation. The original retains actual
    // usage and timing; no partial token counts or execution duration are invented.
    *usage = Usage::default();
    *result = MessageResult::Preserved;
    *finished_at = started_at.clone();
    let parts: HashMap<_, _> = prefix
        .parts
        .iter()
        .map(|part| (part.id, PartId::new()))
        .collect();
    for part in &mut prefix.parts {
        part.id = parts[&part.id];
        part.provider = None;
        if let PartBody::Summary {
            progress:
                ash_core::SummaryProgress::Finished {
                    covered_through,
                    covered_part,
                    ..
                },
        } = &mut part.body
        {
            if *covered_through == source {
                *covered_through = prefix.id;
                if let Some(covered) = covered_part {
                    *covered = *parts.get(covered).ok_or(AppError::Conflict)?;
                }
            }
        }
    }
    Ok(Some(prefix))
}
