//! Candidate-only tool lifecycle. The writer owns the live payload, while
//! publication and history only retain the fixed-size projection.
use super::*;
use crate::session_publication::{ConfirmedTool, ToolEndPhase, ToolItem};
use ash_core::{ToolCallId, ToolOutput, ToolResource};
use serde_json::Value;

pub(crate) const MAX_TOOL_PAYLOAD_BYTES: usize = 16 * 1024;

pub(super) struct ToolDraft {
    item: ToolItem,
    input: Option<Value>,
}

impl ToolDraft {
    pub(super) fn id(&self) -> ItemId {
        self.item.id
    }
    pub(super) fn position(&self) -> Position {
        self.item.position
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ToolDetail {
    #[serde(
        default,
        deserialize_with = "present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub input: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<ToolDetailResult>,
}

fn present_value<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolDetailResult {
    Output { text: String },
    Error { message: String },
    Unknown,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BatchMember {
    pub index: usize,
    pub count: usize,
}

// Replay reads the stored call and response boundaries from this body.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Body {
    pub(super) call_id: ToolCallId,
    pub(super) name: Arc<str>,
    pub(super) member: BatchMember,
    pub(super) detail: ToolDetail,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Preview {
    pub(super) call_id: ToolCallId,
    pub(super) name: Arc<str>,
    pub(super) preview: Arc<str>,
    pub(super) phase: ToolEndPhase,
}

impl SessionOwner {
    pub(crate) fn start_tool(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        id: ItemId,
        call_id: ToolCallId,
        name: String,
    ) -> Result<()> {
        self.check_streaming(execution)?;
        let item = write_session(c, &mut self.publication, |tx, scope| {
            let position = reserve_output(tx, scope, &active_branch(tx, scope, execution)?, id)?;
            tx.execute("INSERT INTO items(id,session_id,branch_id,kind,visibility,body) VALUES (?1,?2,?3,'tool','private','null')",
                params![id.to_string(), scope.session_id.to_string(), scope.branch_id.to_string()]).map_err(db)?;
            let name: Arc<str> = name.into();
            let item = ToolItem {
                id,
                position,
                break_before: false,
                call_id,
                preview: name.clone(),
                name,
            };
            Ok(WriteDecision::Commit {
                value: item.clone(),
                publication: Commit::ReserveTool {
                    execution_id: execution,
                    item,
                }
                .into(),
            })
        })?;
        self.run.tools.push(ToolDraft { item, input: None });
        Ok(())
    }

    pub(crate) fn run_tool(
        &mut self,
        execution: ExecutionId,
        id: ItemId,
        input: Value,
    ) -> Result<()> {
        self.check_streaming(execution)?;
        let tool = self
            .run
            .tools
            .iter_mut()
            .find(|tool| tool.item.id == id && tool.input.is_none())
            .ok_or(AppError::Conflict)?;
        self.publication
            .publish_live(execution, LiveUpdate::ToolRunning(id))?;
        tool.input = Some(input);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn confirm_tools(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        results: &[(ItemId, ToolResult)],
    ) -> Result<()> {
        self.confirm_response(c, execution, results, test_response())
            .map(drop)
    }

    #[cfg(test)]
    pub(crate) fn confirm_tool_response(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        results: &[(ItemId, ToolResult)],
        provider: Option<ProviderResponse>,
    ) -> Result<(Cut, Position)> {
        let (cut, through) = self.confirm_response(
            c,
            execution,
            results,
            provider.unwrap_or_else(test_response),
        )?;
        Ok((cut, through.ok_or(AppError::Conflict)?))
    }

    pub(super) fn live_tool_detail(&self, id: ItemId) -> Option<ToolDetail> {
        self.run
            .tools
            .iter()
            .find(|tool| tool.item.id == id)
            .map(|tool| ToolDetail {
                input: tool.input.clone(),
                result: None,
            })
    }
}

pub(crate) type ToolResult = std::result::Result<ToolOutput, String>;

pub(super) fn confirm_at(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &mut Branch,
    tool: &ToolDraft,
    member: BatchMember,
    result: &ToolResult,
) -> Result<ConfirmedTool> {
    if tool.input.is_none() {
        return Err(AppError::Conflict.into());
    }
    let (phase, result, resource, attachments) = match result {
        Ok(output) => (
            ToolEndPhase::Finished,
            ToolDetailResult::Output {
                text: output.text.clone(),
            },
            receipt(&tool.item.name, output).cloned(),
            output.attachments.as_slice(),
        ),
        Err(message) => (
            ToolEndPhase::Failed,
            ToolDetailResult::Error {
                message: message.clone(),
            },
            None,
            &[] as &[Content],
        ),
    };
    persist(
        tx,
        scope,
        branch,
        tool,
        member,
        (phase, result, resource),
        attachments,
    )
}

pub(super) fn reject_at(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &mut Branch,
    draft: &ToolDraft,
    member: BatchMember,
    input: &Value,
) -> Result<ConfirmedTool> {
    if draft.input.is_some() || super::super::encode(input)?.len() > MAX_TOOL_PAYLOAD_BYTES {
        return Err(AppError::Conflict.into());
    }
    let rejected = ToolDraft {
        item: draft.item.clone(),
        input: Some(input.clone()),
    };
    persist(
        tx,
        scope,
        branch,
        &rejected,
        member,
        (
            ToolEndPhase::Failed,
            ToolDetailResult::Error {
                message: ash_agent::engine::TOOL_CONTEXT_CHANGED.into(),
            },
            None,
        ),
        &[],
    )
}

pub(super) fn abandon_at(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &mut Branch,
    tool: &ToolDraft,
    member: BatchMember,
    outcome: ExecutionOutcome,
) -> Result<ConfirmedTool> {
    let phase = if outcome == ExecutionOutcome::Cancelled {
        ToolEndPhase::Cancelled
    } else {
        ToolEndPhase::Failed
    };
    persist(
        tx,
        scope,
        branch,
        tool,
        member,
        (phase, ToolDetailResult::Unknown, None),
        &[],
    )
}

fn receipt<'a>(name: &str, output: &'a ToolOutput) -> Option<&'a ToolResource> {
    let receipt = output.receipt.as_deref()?;
    if receipt.target_bytes() > 4096 {
        return None;
    }
    match (name, receipt) {
        ("edit", ToolResource::Edit { path })
        | (
            "write",
            ToolResource::File {
                path, read: false, ..
            },
        )
        | (
            "read",
            ToolResource::File {
                path, read: true, ..
            },
        ) if std::path::Path::new(path).is_absolute() => Some(receipt),
        ("webfetch", ToolResource::Url { url })
            if url.starts_with("https://") || url.starts_with("http://") =>
        {
            Some(receipt)
        }
        _ => None,
    }
}

fn persist(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &mut Branch,
    tool: &ToolDraft,
    member: BatchMember,
    (phase, result, resource): (ToolEndPhase, ToolDetailResult, Option<ToolResource>),
    attachments: &[Content],
) -> Result<ConfirmedTool> {
    let item = &tool.item;
    let at = item.position;
    if at >= branch.next_position || branch.head.is_some_and(|head| at <= head.position) {
        return Err(AppError::Conflict.into());
    }
    let span = append_span(tx, scope, branch.head, at)?;
    let body = super::super::encode(&Body {
        call_id: item.call_id.clone(),
        name: item.name.clone(),
        member,
        detail: ToolDetail {
            input: tool.input.clone(),
            result: Some(result),
        },
    })?;
    let preview = super::super::encode(&Preview {
        call_id: item.call_id.clone(),
        name: item.name.clone(),
        preview: item.preview.clone(),
        phase,
    })?;
    let slots = attachments
        .iter()
        .map(InputSlot::from_content)
        .collect::<Vec<_>>();
    let changed = tx.execute("UPDATE items SET position=?4, visibility='public', body=?5, preview=?6, tool_receipt=?7, tool_attachments=?8
        WHERE id=?1 AND session_id=?2 AND branch_id=?3 AND position IS NULL AND kind='tool' AND visibility='private' AND provider IS NULL",
        params![item.id.to_string(), scope.session_id.to_string(), scope.branch_id.to_string(), integer(at.get())?, body, preview, resource.as_ref().map(super::super::encode).transpose()?, super::super::encode(&slots)?]).map_err(db)?;
    if changed != 1 {
        return Err(AppError::Conflict.into());
    }
    insert_images(tx, item.id, attachments)?;
    set_history_head(tx, scope, branch, span, at)?;
    Ok(ConfirmedTool {
        item: item.clone(),
        resource,
        phase,
    })
}

pub(super) fn read_preview(r: &Row<'_>) -> rusqlite::Result<HistoryItem> {
    let preview: Preview = super::super::decode(r.get("preview")?)?;
    Ok(HistoryItem::Tool(ConfirmedTool {
        item: ToolItem {
            id: id(r, "id")?,
            position: position(r, "position")?.ok_or(rusqlite::Error::InvalidQuery)?,
            break_before: false,
            call_id: preview.call_id,
            name: preview.name,
            preview: preview.preview,
        },
        phase: preview.phase,
        resource: r
            .get::<_, Option<String>>("tool_receipt")?
            .map(super::super::decode)
            .transpose()?,
    }))
}

pub(super) fn read_detail(row: &Row<'_>) -> Result<ToolDetail> {
    Ok(read_body(row, 0)?.detail)
}

fn read_body(row: &Row<'_>, column: usize) -> Result<Body> {
    let body = row
        .get_ref(column)
        .and_then(|value| Ok(value.as_str()?))
        .map_err(db)?;
    if body.len() > 12 * MAX_TOOL_PAYLOAD_BYTES + 512 {
        return Err(AppError::PayloadTooLarge.into());
    }
    serde_json::from_str(body).map_err(|_| AppError::Forbidden.into())
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub(super) fn replay_call(
    row: &Row<'_>,
    column: usize,
) -> Result<(BatchMember, ash_core::ToolCall, usize)> {
    let Body {
        call_id,
        name,
        member,
        detail,
    } = read_body(row, column)?;
    let arguments = detail.input.ok_or(AppError::Forbidden)?;
    let (result, result_bytes) = match detail.result {
        Some(ToolDetailResult::Output { text }) => {
            let len = text.len();
            (Ok(ToolOutput::from(text)), len)
        }
        Some(ToolDetailResult::Error { message }) => {
            let len = message.len();
            (Err(message), len)
        }
        Some(ToolDetailResult::Unknown) | None => return Err(AppError::Forbidden.into()),
    };
    let mut input = ash_core::ByteCount(0);
    serde_json::to_writer(&mut input, &arguments).map_err(|_| AppError::Forbidden)?;
    if !valid_name(&name)
        || call_id.as_str().is_empty()
        || call_id.as_str().len() > 96
        || input.0 > MAX_TOOL_PAYLOAD_BYTES
        || result_bytes > MAX_TOOL_PAYLOAD_BYTES
    {
        return Err(AppError::Forbidden.into());
    }
    let bytes = input.0 + result_bytes + name.len() + call_id.as_str().len();
    Ok((
        member,
        ash_core::ToolCall {
            id: call_id,
            name: name.to_string(),
            arguments,
            result,
        },
        bytes,
    ))
}
