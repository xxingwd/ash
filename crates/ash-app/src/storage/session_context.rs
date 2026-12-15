//! Frozen model context attached to a claimed flat input. The public projection
//! never exposes the model-facing record, and baselines have no public Item.
use super::*;
use crate::session_publication::ContextItem;
use ash_core::{ContextRecord, ContextUpdate};
use std::{collections::BTreeSet, path::Path};

const MAX_INSTRUCTION_BODY_BYTES: usize = 16 * 1024;
const MAX_INSTRUCTION_PATH_BYTES: usize = 4 * 1024;
pub(crate) const MAX_CONTEXT_BODY_BYTES: usize = 512 * 1024;
pub(crate) const MAX_RECORDS: usize = 16;
pub(super) const MAX_INITIAL_CONTEXT_ITEMS: u64 = 4;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Body {
    pub execution: Uuid,
    pub at: Anchor,
    pub effect: Effect,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Anchor {
    Initial {
        #[serde(with = "decimal_position")]
        claimed_position: Position,
    },
    Inbox {
        #[serde(with = "decimal_position")]
        received_mark_position: Position,
    },
    Response {
        #[serde(with = "decimal_position")]
        response_end_position: Position,
    },
    Standalone {
        #[serde(with = "decimal_position")]
        previous_position: Position,
    },
}

mod decimal_position {
    use super::Position;
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(
        value: &Position,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Position, D::Error> {
        let text = String::deserialize(deserializer)?;
        let position: Position = text.parse().map_err(D::Error::custom)?;
        if text != position.to_string() {
            return Err(D::Error::custom("expected canonical decimal position"));
        }
        Ok(position)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Effect {
    Baseline {
        values: Vec<ContextRecord>,
        system: String,
    },
    Updates {
        updates: Vec<ContextRecord>,
        reset_continuation: bool,
    },
}

impl Effect {
    pub(crate) fn updates(updates: Vec<ContextRecord>) -> Self {
        Self::Updates {
            updates,
            reset_continuation: false,
        }
    }

    fn records(&self) -> &[ContextRecord] {
        match self {
            Self::Baseline { values, .. } => values,
            Self::Updates { updates, .. } => updates,
        }
    }

    pub(super) fn is_baseline(&self) -> bool {
        matches!(self, Self::Baseline { .. })
    }

    pub(super) fn private(&self) -> bool {
        self.is_baseline() || self.records().is_empty()
    }

    fn validate(&self, anchor: &Anchor) -> Result<()> {
        let records = self.records();
        if records.is_empty()
            && !matches!(
                self,
                Self::Updates {
                    reset_continuation: true,
                    ..
                }
            )
        {
            return Err(AppError::Forbidden.into());
        }
        if records.len() > MAX_RECORDS {
            return Err(AppError::PayloadTooLarge.into());
        }
        let mut kinds = BTreeSet::new();
        for record in records {
            if !kinds.insert(record.kind()) {
                return Err(AppError::Forbidden.into());
            }
            validate_record(record, self.is_baseline())?;
        }
        match self {
            Self::Baseline { values, system } if matches!(anchor, Anchor::Initial { .. }) => {
                super::compaction::validate_frozen_context(values, system)
            }
            Self::Baseline { .. } => Err(AppError::Forbidden.into()),
            Self::Updates {
                reset_continuation: false,
                ..
            } => Ok(()),
            Self::Updates {
                reset_continuation: true,
                ..
            } if !matches!(anchor, Anchor::Initial { .. }) => Ok(()),
            Self::Updates { .. } => Err(AppError::Forbidden.into()),
        }
    }
}

impl Body {
    pub(super) fn claimed_position(&self) -> Option<Position> {
        match self.at {
            Anchor::Initial { claimed_position } => Some(claimed_position),
            _ => None,
        }
    }
}

impl SessionOwner {
    pub(crate) fn confirm_initial_context(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        input: Position,
        id: ItemId,
        effect: Effect,
    ) -> Result<()> {
        self.check_streaming(execution)?;
        let private = effect.is_baseline();
        let body = Body {
            execution: execution.0,
            at: Anchor::Initial {
                claimed_position: input,
            },
            effect,
        };
        self.publication.write(c, |tx, scope| {
            let mut branch = active_branch(tx, scope, execution)?;
            let head = branch.head.ok_or(AppError::Conflict)?;
            let claimed: bool = tx
                .query_row(
                    "SELECT consumed_through IS NULL AND EXISTS (
                   SELECT 1 FROM items WHERE session_id=?1 AND branch_id=?2 AND position=?3
                   AND kind='message' AND visibility='public') FROM sessions WHERE id=?1",
                    params![
                        scope.session_id.to_string(),
                        scope.branch_id.to_string(),
                        integer(input.get())?
                    ],
                    |row| row.get(0),
                )
                .map_err(db)?;
            if !claimed
                || successor(head.position)? != integer(branch.next_position.get())?
                || (private && head.position != input)
                || head.position.get().saturating_sub(input.get()) >= MAX_INITIAL_CONTEXT_ITEMS
                || (head.position != input
                    && !precedes_acceptance(tx, scope, input, head, execution)?)
            {
                return Err(AppError::Conflict.into());
            }
            let (item, span) = insert(tx, scope, &branch, execution, id, &body)?;
            let position = item.position;
            let publication = if private {
                set_private_head(tx, scope, span, position)?;
                Commit::Execution {
                    id: execution,
                    change: ExecutionCommit::Continue,
                    messages: vec![],
                    queue: None,
                }
            } else {
                set_history_head(tx, scope, &mut branch, span, position)?;
                Commit::AddContext {
                    execution_id: execution,
                    item,
                }
            };
            Ok(WriteDecision::Commit {
                value: (),
                publication,
            })
        })
    }
}

pub(crate) struct UpdateBatch {
    pub id: ItemId,
    pub records: Vec<ContextRecord>,
    pub reset_continuation: bool,
}

pub(super) fn insert_updates(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &mut Branch,
    execution: ExecutionId,
    at: Anchor,
    update: UpdateBatch,
) -> Result<Option<ContextItem>> {
    let previous = branch.head.ok_or(AppError::Conflict)?.position;
    if successor(previous)? != integer(branch.next_position.get())? {
        return Err(AppError::Conflict.into());
    }
    let body = Body {
        execution: execution.0,
        at,
        effect: Effect::Updates {
            updates: update.records,
            reset_continuation: update.reset_continuation,
        },
    };
    let (item, span) = insert(tx, scope, branch, execution, update.id, &body)?;
    if body.effect.private() {
        set_private_head(tx, scope, span, item.position)?;
        branch.head = Some(Cut {
            span,
            position: item.position,
        });
        Ok(None)
    } else {
        set_history_head(tx, scope, branch, span, item.position)?;
        Ok(Some(item))
    }
}

fn set_private_head(
    tx: &Transaction<'_>,
    scope: BranchScope,
    span: Uuid,
    position: Position,
) -> Result<()> {
    tx.execute(
        "UPDATE branches SET head_span_id=?3,head_position=?4 WHERE session_id=?1 AND id=?2",
        params![
            scope.session_id.to_string(),
            scope.branch_id.to_string(),
            span.to_string(),
            integer(position.get())?
        ],
    )
    .map_err(db)?;
    Ok(())
}

impl SessionOwner {
    pub(crate) fn confirm_standalone_context(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        update: UpdateBatch,
    ) -> Result<()> {
        self.check_streaming(execution)?;
        if !self.reserved.is_empty() {
            return Err(AppError::Conflict.into());
        }
        self.publication.write(c, |tx, scope| {
            let mut branch = active_branch(tx, scope, execution)?;
            let previous_position = branch.head.ok_or(AppError::Conflict)?.position;
            let publication = Commit::Execution {
                id: execution,
                change: ExecutionCommit::Continue,
                messages: vec![],
                queue: None,
            };
            let item = insert_updates(
                tx,
                scope,
                &mut branch,
                execution,
                Anchor::Standalone { previous_position },
                update,
            )?;
            validate_accepted(tx, scope, &branch, execution)?;
            Ok(WriteDecision::Commit {
                value: (),
                publication: with_update(publication, execution, item),
            })
        })
    }
}

pub(super) fn validate_accepted(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &Branch,
    execution: ExecutionId,
) -> Result<()> {
    let consumed = tx
        .query_row(
            "SELECT consumed_through FROM sessions WHERE id=?1",
            [scope.session_id.to_string()],
            |row| position(row, "consumed_through"),
        )
        .map_err(db)?
        .ok_or(AppError::Conflict)?;
    model_history::validate_context_replay(
        tx,
        scope,
        branch.head.ok_or(AppError::Conflict)?,
        execution,
        consumed,
    )
}

pub(super) fn with_update(
    commit: Commit,
    execution_id: ExecutionId,
    item: Option<ContextItem>,
) -> Commit {
    match item {
        Some(item) => Commit::WithContext {
            commit: Box::new(commit),
            execution_id,
            item,
        },
        None => commit,
    }
}

fn insert(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &Branch,
    execution: ExecutionId,
    id: ItemId,
    body: &Body,
) -> Result<(ContextItem, Uuid)> {
    body.effect.validate(&body.at)?;
    let encoded = super::super::encode(body)?;
    if encoded.len() > MAX_CONTEXT_BODY_BYTES {
        return Err(AppError::PayloadTooLarge.into());
    }
    let instructions = body
        .effect
        .records()
        .iter()
        .find_map(|record| match &record.update {
            ContextUpdate::Instructions { files } => files.first(),
            _ => None,
        });
    if let Some(file) = instructions {
        let (_, directory) = super::super::workspaces::stats_workspace(tx, scope.session_id)?;
        if directory.join("AGENTS.md") != Path::new(&file.path) {
            return Err(AppError::Forbidden.into());
        }
    }
    let private = body.effect.private();
    let position = reserve_output(tx, scope, execution, id)?;
    let item = ContextItem {
        id,
        position,
        break_before: false,
    };
    let span = append_span(tx, scope, branch.head, position)?;
    let preview = (!private)
        .then(|| super::super::encode(&item.text()))
        .transpose()?;
    tx.execute(
        "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview)
         VALUES (?1,?2,?3,?4,'context',?5,?6,?7)",
        params![
            id.to_string(),
            scope.session_id.to_string(),
            scope.branch_id.to_string(),
            integer(position.get())?,
            if private { "private" } else { "public" },
            encoded,
            preview
        ],
    )
    .map_err(db)?;
    Ok((item, span))
}

pub(super) fn read_preview(r: &Row<'_>) -> rusqlite::Result<HistoryItem> {
    let item = ContextItem {
        break_before: false,
        id: id(r, "id")?,
        position: position(r, "position")?.ok_or(rusqlite::Error::InvalidQuery)?,
    };
    if super::super::decode::<String>(r.get("preview")?)? != item.text() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(HistoryItem::Context(item))
}

pub(super) fn read_body(r: &Row<'_>, column: usize) -> Result<Body> {
    let encoded = r
        .get_ref(column)
        .and_then(|value| Ok(value.as_str()?))
        .map_err(db)?;
    if encoded.len() > MAX_CONTEXT_BODY_BYTES {
        return Err(AppError::PayloadTooLarge.into());
    }
    let body: Body = serde_json::from_str(encoded).map_err(|_| AppError::Forbidden)?;
    body.effect.validate(&body.at)?;
    Ok(body)
}

fn validate_record(record: &ContextRecord, baseline: bool) -> Result<()> {
    match &record.update {
        ContextUpdate::Instructions { files } => match files.as_slice() {
            [] => Ok(()),
            [file] => {
                if file.path.len() > MAX_INSTRUCTION_PATH_BYTES
                    || file.body.len() > MAX_INSTRUCTION_BODY_BYTES
                {
                    return Err(AppError::PayloadTooLarge.into());
                }
                let path = Path::new(&file.path);
                if !path.is_absolute() || !path.file_name().is_some_and(|name| name == "AGENTS.md")
                {
                    return Err(AppError::Forbidden.into());
                }
                Ok(())
            }
            _ => Err(AppError::Forbidden.into()),
        },
        ContextUpdate::SkillCatalog { .. }
        | ContextUpdate::ActiveSkill { .. }
        | ContextUpdate::McpCatalog { .. }
        | ContextUpdate::Environment { .. } => Ok(()),
        ContextUpdate::Section { source, key, .. }
            if key == "guidance"
                && (source == "skills"
                    || baseline
                        && matches!(source.as_str(), "core" | "profile" | "collaboration")) =>
        {
            Ok(())
        }
        ContextUpdate::Section { .. } => Err(AppError::Forbidden.into()),
    }
}

pub(super) fn precedes_acceptance(
    c: &Connection,
    scope: BranchScope,
    input: Position,
    head: Cut,
    execution: ExecutionId,
) -> Result<bool> {
    let Some(count) = head
        .position
        .get()
        .checked_sub(input.get())
        .filter(|count| (1..=MAX_INITIAL_CONTEXT_ITEMS).contains(count))
    else {
        return Ok(false);
    };
    let mut stmt = c
        .prepare(
            "SELECT position,visibility,body FROM items WHERE session_id=?1 AND branch_id=?2
        AND position BETWEEN ?3 AND ?4 AND kind='context' AND provider IS NULL ORDER BY position",
        )
        .map_err(db)?;
    let mut rows = stmt
        .query(params![
            scope.session_id.to_string(),
            scope.branch_id.to_string(),
            successor(input)?,
            integer(head.position.get())?
        ])
        .map_err(db)?;
    for offset in 1..=count {
        let Some(row) = rows.next().map_err(db)? else {
            return Ok(false);
        };
        let body = read_body(row, 2)?;
        let private = row.get::<_, String>(1).map_err(db)? == "private";
        if body.execution != execution.0
            || body.claimed_position() != Some(input)
            || body.effect.is_baseline() != private
            || private && offset != 1
            || row.get::<_, i64>(0).map_err(db)? != integer(input.get() + offset)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}
