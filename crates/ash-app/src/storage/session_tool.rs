//! Candidate-only tool lifecycle. The writer owns the live payload, while
//! publication and history only retain the fixed-size projection.
use super::*;
use crate::session_publication::{ConfirmedTool, ToolEndPhase, ToolItem};
use ash_core::{ToolCallId, ToolOutput, ToolResource};
use serde_json::Value;

pub(crate) struct ToolStart {
    pub id: ItemId,
    pub parent_tool_id: Option<ItemId>,
    pub call_id: ToolCallId,
    pub name: Arc<str>,
    pub preview: Arc<str>,
}

pub(super) struct ToolDraft {
    item: ToolItem,
    input: Option<Value>,
}

impl ToolDraft {
    pub(super) fn is_script(&self) -> bool {
        self.item.parent_tool_id.is_none()
            && self.item.name.as_ref() == ash_agent::engine::SCRIPT_NAME
    }
    pub(super) fn id(&self) -> ItemId {
        self.item.id
    }
    pub(super) fn parent_tool_id(&self) -> Option<ItemId> {
        self.item.parent_tool_id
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
    pub background: bool,
    pub parent_tool_id: Option<ItemId>,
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
    pub(super) parent_tool_id: Option<ItemId>,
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
        start: ToolStart,
    ) -> Result<()> {
        if let Some(parent) = start.parent_tool_id {
            if !self.run.tools.iter().any(|draft| {
                draft.id() == parent && draft.parent_tool_id().is_none() && draft.input.is_some()
            }) {
                return Err(AppError::Conflict.into());
            }
        }
        self.reserve_tool(c, execution, start)
    }

    fn reserve_tool(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        start: ToolStart,
    ) -> Result<()> {
        self.check_streaming(execution)?;
        let ToolStart {
            id,
            parent_tool_id,
            call_id,
            name,
            preview,
        } = start;
        let item = write_session(c, &mut self.publication, |tx, scope| {
            let position = reserve_output(tx, scope, &active_branch(tx, scope, execution)?, id)?;
            tx.execute("INSERT INTO items(id,session_id,branch_id,kind,visibility,body) VALUES (?1,?2,?3,'tool','private','null')",
                params![id.to_string(), scope.session_id.to_string(), scope.branch_id.to_string()]).map_err(db)?;
            let item = ToolItem {
                parent_tool_id,
                id,
                position,
                break_before: false,
                call_id,
                name,
                preview,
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

    /// Delayed children belong to an already confirmed exec. They have no
    /// provider response of their own and never reopen the parent's batch.
    pub(crate) fn confirm_background(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        parts: &[ash_core::Part],
    ) -> Result<()> {
        if !self.run.tools.is_empty() {
            return Err(AppError::Conflict.into());
        }
        let mut results = Vec::with_capacity(parts.len());
        for part in parts {
            let Some(ash_core::ItemBody::Tool {
                call_id,
                name,
                preview,
                progress: ash_core::ToolProgress::Finished { input, result },
            }) = part.body.output()
            else {
                return Err(AppError::Conflict.into());
            };
            let parent = ItemId::from(Uuid::from(part.parent_tool_id.ok_or(AppError::Conflict)?));
            if !self.run.scripts.contains(&parent) {
                return Err(AppError::Conflict.into());
            }
            let id = ItemId::from(Uuid::from(part.id));
            let preview: Arc<str> = preview.summary().into();
            self.reserve_tool(
                c,
                execution,
                ToolStart {
                    id,
                    parent_tool_id: Some(parent),
                    call_id: call_id.clone(),
                    name: name.as_str().into(),
                    preview: preview.clone(),
                },
            )?;
            self.run_tool(execution, id, input.clone())?;
            results.push(CompletedTool {
                id,
                preview,
                result: result.clone(),
            });
        }
        let drafts = output_drafts(&self.publication, &self.run.reasoning, &self.run.tools);
        write_session(c, &mut self.publication, |tx, scope| {
            let mut branch = active_branch(tx, scope, execution)?;
            let items = persist_output(
                tx,
                scope,
                &mut branch,
                drafts,
                OutputEnd::Confirmed(&results),
            )?;
            Ok(WriteDecision::Commit {
                value: (),
                publication: Commit::Execution {
                    id: execution,
                    change: ExecutionCommit::Response {
                        items,
                        context: None,
                    },
                }
                .into(),
            })
        })?;
        self.run.tools.clear();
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
        results: &[CompletedTool],
    ) -> Result<()> {
        self.confirm_response(c, execution, results, test_response())
            .map(drop)
    }

    #[cfg(test)]
    pub(crate) fn confirm_tool_response(
        &mut self,
        c: &mut Connection,
        execution: ExecutionId,
        results: &[CompletedTool],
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

pub(crate) struct CompletedTool {
    pub id: ItemId,
    pub preview: Arc<str>,
    pub result: std::result::Result<ToolOutput, String>,
}

#[cfg(test)]
impl CompletedTool {
    pub(crate) fn success(id: ItemId, output: ToolOutput) -> Self {
        Self {
            id,
            preview: "".into(),
            result: Ok(output),
        }
    }
}

pub(super) fn confirm_at(
    tx: &Transaction<'_>,
    scope: BranchScope,
    branch: &mut Branch,
    tool: &ToolDraft,
    member: BatchMember,
    completed: &CompletedTool,
) -> Result<ConfirmedTool> {
    if tool.input.is_none() {
        return Err(AppError::Conflict.into());
    }
    let (phase, result, resource, attachments) = match &completed.result {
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
        (phase, result, resource, &completed.preview),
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
    if draft.input.is_some() {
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
            &draft.item.preview,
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
        (phase, ToolDetailResult::Unknown, None, &tool.item.preview),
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
    (phase, result, resource, description): (
        ToolEndPhase,
        ToolDetailResult,
        Option<ToolResource>,
        &Arc<str>,
    ),
    attachments: &[Content],
) -> Result<ConfirmedTool> {
    let item = ToolItem {
        preview: description.clone(),
        ..tool.item.clone()
    };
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
        parent_tool_id: item.parent_tool_id,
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
        item,
        resource,
        phase,
    })
}

pub(super) fn read_preview(r: &Row<'_>) -> rusqlite::Result<HistoryItem> {
    let preview: Preview = super::super::decode(r.get("preview")?)?;
    Ok(HistoryItem::Tool(ConfirmedTool {
        item: ToolItem {
            parent_tool_id: preview.parent_tool_id,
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
    serde_json::from_str(body).map_err(|_| AppError::Forbidden.into())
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
    if name.is_empty() || call_id.as_str().is_empty() {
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
