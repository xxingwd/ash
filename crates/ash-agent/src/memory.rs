//! A single-execution, in-memory host for the default engine.
//!
//! No App, Project, database, global configuration, or control-response loop is
//! required. Initial input is the current exchange in `RunRequest::context`.
//! Runtime input injection and persistent multi-turn sessions are not exposed.
//! Confirmation lasts only for this process; cancellation never rolls back tools'
//! filesystem or network effects. Tool failures remain facts in `ToolProgress`,
//! while execution failures retain their original `AshError` in `RunResult`.

use crate::{engine, parts, Agent};
use ash_core::{
    AppError, AshError, CancellationToken, ItemId, MessageKind, ModelClient, ModelContext, Part,
    PartBody, PartId, SessionId, ToolProgress, TurnId, TurnResult, Usage,
};
use std::{collections::HashSet, sync::Arc};
use tokio::{sync::watch, task::JoinHandle};

const MAX_TEMPORARY_BYTES: usize = 8 * 1024 * 1024;

/// Inputs owned by one execution. IDs need not refer to database rows.
pub struct RunRequest {
    pub session_id: SessionId,
    pub turn_id: TurnId,
    /// Must include the initial input as a current exchange (`with_current`).
    pub context: ModelContext,
    /// Parent cancellation; cancelling the handle does not cancel this parent.
    pub cancellation: CancellationToken,
    /// Shared model/tool permits. Context capacity is configured on `Agent`.
    pub limits: engine::Limits,
}

impl RunRequest {
    /// Allocate fresh identities, retaining the caller's context and resources.
    pub fn new(
        context: ModelContext,
        cancellation: CancellationToken,
        limits: engine::Limits,
    ) -> Self {
        Self {
            session_id: SessionId::new(),
            turn_id: TurnId::new(),
            context,
            cancellation,
            limits,
        }
    }
}

/// Latest replaceable observation, not a commit receipt or a recovery log.
#[derive(Clone, Default)]
pub struct Observation {
    /// At most 128 public previews with a shared 64 KiB text/name budget.
    /// No images, provider payloads, tool arguments or tool result bodies enter
    /// observation. An empty tail revokes the previous temporary tail.
    pub temporary: Arc<[TemporaryPart]>,
    /// The preview omitted public parts or text; full confirmed facts are in RunResult.
    pub preview_truncated: bool,
    /// Number of confirmed parts, all of which are available in the final result.
    pub confirmed_parts: usize,
    /// Latest reported cumulative usage; missing provider usage is not inferred.
    pub usage: Usage,
}

/// A temporary public preview, never a confirmed fact.
#[derive(Clone)]
pub struct TemporaryPart {
    pub part_id: PartId,
    pub body: TemporaryBody,
}

/// Deliberately excludes potentially large/private tool and image bodies.
#[derive(Clone)]
pub enum TemporaryBody {
    Text(String),
    Reasoning(String),
    Tool { name: String, finished: bool },
    Summary { finished: bool },
}

/// A bounded latest-value subscription. Slow readers skip intermediate snapshots.
/// Dropping this value does not cancel the run. No control requests are exposed.
pub struct Observer(watch::Receiver<Observation>);

impl Observer {
    /// Read the latest snapshot without holding an internal channel lock.
    pub fn snapshot(&self) -> Observation {
        self.0.borrow().clone()
    }

    /// Await a newer snapshot, or `None` after the host finishes.
    pub async fn next(&mut self) -> Option<Observation> {
        self.0.changed().await.ok()?;
        Some(self.0.borrow_and_update().clone())
    }
}

/// Final confirmed facts and the original typed execution error.
/// Use `error`
/// (for example `AshError::Protocol` or `AshError::App`) for programmatic decisions.
/// Normal stop, Yield, cancellation, interruption and truncation remain distinct
/// in `outcome.result`.
pub struct RunResult {
    pub session_id: SessionId,
    pub outcome: engine::ExecutionOutcome,
    pub error: Option<AshError>,
    /// Local preparation, capacity, and adapter-call counts; separate from provider Usage.
    /// Available at completion, not through the latest-value Observer or persistent history.
    pub stats: engine::ModelCallStats,
    /// Complete confirmed output, in confirmation order; excludes temporary output.
    pub parts: Vec<Part>,
}

/// Owns the run, not its observer. `wait` preserves the handle if its future is
/// dropped. Dropping the handle requests cancellation; its single supervisor
/// continues draining confirmations and awaiting engine/tool cleanup. Use
/// `discard().await` to cancel and explicitly wait for that cleanup.
/// No cancellation operation promises rollback of external effects.
pub struct RunHandle {
    cancellation: CancellationToken,
    host_closed: CancellationToken,
    task: JoinHandle<RunResult>,
}

impl RunHandle {
    /// Request cancellation of this execution, including model/tool waits.
    pub fn cancel(&self) {
        self.cancellation.cancel();
    }

    /// Close the confirmation host and cancel execution. Pending control replies
    /// are dropped, and the final typed failure is `AppError::StorageUnavailable`.
    /// Already confirmed facts remain available from `wait`.
    pub fn close_host(&self) {
        self.host_closed.cancel();
        self.cancel();
    }

    /// Wait for engine and host cleanup. Call only once after it returns `Ok` or
    /// `Err`; task panic/cancellation is a typed `JoinError`, not execution success.
    pub async fn wait(&mut self) -> Result<RunResult, tokio::task::JoinError> {
        (&mut self.task).await
    }

    /// Cancel, wait for cleanup, and discard the run's facts explicitly.
    pub async fn discard(mut self) -> Result<(), tokio::task::JoinError> {
        self.cancel();
        self.wait().await.map(|_| ())
    }
}

impl Drop for RunHandle {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Start a single run on the current Tokio runtime. The host alone acknowledges
/// engine control requests. Observation retains only one bounded temporary tail;
/// slow or absent observers never block confirmation. Confirmed history is kept
/// in memory until returned, rather than discarded with observation snapshots.
///
/// # Errors
/// Rejects a context without an initial current exchange before starting tasks.
pub fn run(
    model: Arc<dyn ModelClient>,
    agent: Agent,
    request: RunRequest,
) -> Result<(RunHandle, Observer), AshError> {
    if request.context.current().is_none() {
        return Err(AshError::Config("initial current input is required".into()));
    }
    let cancellation = request.cancellation.child_token();
    let host_closed = CancellationToken::new();
    let (sender, receiver) = engine::channel(32);
    let (observations, observer) = watch::channel(Observation::default());
    let turn_id = request.turn_id;
    let execution = engine::Execution {
        session_id: request.session_id,
        kind: MessageKind::Normal,
        committer: engine::Committer::new(turn_id, sender.clone()),
        events: engine::Events::new(turn_id, "memory".into(), sender).with_inbox(),
        cancellation: cancellation.clone(),
        limits: request.limits,
    };
    let context = engine::ExecutionContext {
        model: request.context,
        compaction: None,
    };
    let host_shutdown = host_closed.clone();
    let host_cancellation = cancellation.clone();
    let task = tokio::spawn(async move {
        let final_observations = observations.clone();
        let host = Host::new(turn_id, observations);
        let (mut report, (parts, host_error)) = tokio::join!(
            engine::run_with_failure(model, agent, context, execution),
            host.serve(receiver, &host_shutdown, &host_cancellation),
        );
        let host_error = host_error.or_else(|| {
            host_shutdown
                .is_cancelled()
                .then_some(AppError::StorageUnavailable)
        });
        if let Some(error) = host_error {
            let error = AshError::App(error);
            report.outcome.result = TurnResult::Failed(error.to_string());
            report.error = Some(error);
        }
        final_observations.send_replace(Observation {
            confirmed_parts: parts.len(),
            usage: report.outcome.usage,
            ..Observation::default()
        });
        RunResult {
            session_id: request.session_id,
            outcome: report.outcome,
            error: report.error,
            stats: report.stats,
            parts,
        }
    });
    Ok((
        RunHandle {
            cancellation,
            host_closed,
            task,
        },
        Observer(observer),
    ))
}

struct Host {
    messages: Vec<engine::InboxInput>,
    receipt: Option<Part>,
    turn_id: TurnId,
    temporary: Temporary,
    confirmed: Vec<Part>,
    staged: Option<Arc<[Part]>>,
    usage: Usage,
    confirmed_usage: Usage,
    fault: Option<AppError>,
    observations: watch::Sender<Observation>,
}

impl Host {
    fn new(turn_id: TurnId, observations: watch::Sender<Observation>) -> Self {
        Self {
            turn_id,
            temporary: Temporary::default(),
            messages: Vec::new(),
            receipt: None,
            confirmed: Vec::new(),
            staged: None,
            usage: Usage::default(),
            confirmed_usage: Usage::default(),
            fault: None,
            observations,
        }
    }

    async fn serve(
        mut self,
        mut receiver: engine::Receiver,
        closed: &CancellationToken,
        cancellation: &CancellationToken,
    ) -> (Vec<Part>, Option<AppError>) {
        loop {
            let event = tokio::select! {
                biased;
                () = closed.cancelled() => break,
                event = receiver.recv() => match event {
                    Some(event) => event,
                    None => break,
                },
            };
            if let Err(error) = self.handle(event, cancellation) {
                // Stage has no reply. Keep a sticky rejection so its Commit/Inspect
                // gets the failure instead of acknowledging an earlier candidate.
                self.staged = None;
                self.fault.get_or_insert(error);
                cancellation.cancel();
            }
        }
        self.temporary = Temporary::default();
        self.publish();
        (self.confirmed, self.fault)
    }

    fn publish(&self) {
        let (temporary, preview_truncated) = self.temporary.preview();
        self.observations.send_replace(Observation {
            temporary,
            preview_truncated,
            confirmed_parts: self.confirmed.len(),
            usage: self.usage,
        });
    }

    fn check(&self, turn_id: TurnId) -> Result<(), AppError> {
        if turn_id != self.turn_id {
            return Err(AppError::Conflict);
        }
        self.fault.map_or(Ok(()), Err)
    }

    fn handle(
        &mut self,
        event: engine::EngineEvent,
        cancellation: &CancellationToken,
    ) -> Result<(), AppError> {
        use engine::EngineEvent;
        match event {
            EngineEvent::Retry { reply, .. } => {
                let _ = reply.send(Ok(false));
            }
            EngineEvent::AcceptInput { turn_id, reply } => {
                let result = if cancellation.is_cancelled() {
                    Err(AshError::Cancelled)
                } else {
                    self.check(turn_id).map_err(Into::into)
                };
                let _ = reply.send(result);
            }
            EngineEvent::Script {
                turn_id,
                parent,
                mut input,
            } => {
                self.check(turn_id)?;
                input.content.insert(
                    0,
                    ash_core::Content::Text(format!("[script parent_tool_id={parent}]")),
                );
                self.messages.push(engine::InboxInput {
                    id: ItemId::new(),
                    content: Arc::new(input),
                });
            }
            EngineEvent::Inbox { turn_id, reply } => {
                let batch = (!self.messages.is_empty()).then(|| engine::InputBatch {
                    part_id: PartId::new(),
                    inputs: std::mem::take(&mut self.messages),
                });
                self.receipt = batch.as_ref().map(engine::InputBatch::part);
                let _ = reply.send(self.check(turn_id).map(|()| batch).map_err(Into::into));
            }
            EngineEvent::CloseInbox { turn_id, reply } => {
                let _ = reply.send(self.check(turn_id).map_err(Into::into));
            }
            EngineEvent::Inspect { turn_id, reply } => {
                let _ = reply.send(
                    self.check(turn_id)
                        .map(|()| self.temporary.parts.clone())
                        .map_err(Into::into),
                );
            }
            EngineEvent::Stage { turn_id, parts } => {
                self.check(turn_id)?;
                if self.staged.is_some()
                    || parts
                        .iter()
                        .any(|part| self.confirmed.iter().any(|old| old.id == part.id))
                {
                    return Err(AppError::Conflict);
                }
                self.temporary.validate_stage(&parts)?;
                self.staged = Some(parts);
            }
            EngineEvent::Commit(request) => {
                let result = self.commit(request.turn_id, &request.part_ids, request.usage);
                let _ = request.reply.send(result.map_err(Into::into));
            }
            EngineEvent::Change {
                turn_id,
                changes,
                usage,
            } => {
                self.check(turn_id)?;
                for change in changes {
                    self.temporary.apply(change)?;
                }
                self.usage = usage;
                self.publish();
            }
            EngineEvent::Tool { turn_id, part } => {
                self.check(turn_id)?;
                self.temporary.put(*part)?;
                self.publish();
            }
        }
        Ok(())
    }

    fn commit(
        &mut self,
        turn_id: TurnId,
        ids: &[PartId],
        usage: Usage,
    ) -> Result<Arc<[Part]>, AppError> {
        self.check(turn_id)?;
        let parts = self.staged.take().ok_or(AppError::Conflict)?;
        if !parts.iter().map(|part| part.id).eq(ids.iter().copied())
            || !usage.covers(self.usage)
            || !usage.covers(self.confirmed_usage)
        {
            return Err(AppError::Conflict);
        }
        // Validate the entire candidate before installing any confirmed state.
        for part in parts.iter() {
            match &part.body {
                PartBody::Received { .. } if self.receipt.take().as_ref() != Some(part) => {
                    return Err(AppError::Conflict)
                }
                PartBody::Output(ash_core::ItemBody::Summary {
                    progress: ash_core::ItemSummary::Finished { covered, .. },
                }) if !matches!(covered, ash_core::TurnCursor::ThroughItem { turn_id, item_id }
                    if *turn_id == self.turn_id && self.confirmed.iter().any(|old|
                        ItemId::from(uuid::Uuid::from(old.id)) == *item_id)) =>
                {
                    return Err(AppError::Conflict)
                }
                _ => {}
            }
        }
        self.confirmed.extend(parts.iter().cloned());
        self.confirmed_usage = usage;
        self.usage = usage;
        self.temporary = Temporary::default();
        self.publish();
        Ok(parts)
    }
}

fn preview_tail(text: &str, budget: &mut usize, truncated: &mut bool) -> String {
    let mut start = text.len().saturating_sub(*budget);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    *truncated |= start != 0;
    let tail = &text[start..];
    *budget -= tail.len();
    tail.to_owned()
}

/// Temporary tail with host-owned previews, budgets and completion tracking.
/// Part update and stage-order rules are shared with the persistent host.
#[derive(Default)]
struct Temporary {
    parts: Vec<Part>,
    ended: HashSet<PartId>,
    bytes: usize,
}

impl Temporary {
    fn preview(&self) -> (Arc<[TemporaryPart]>, bool) {
        let mut budget = 64 * 1024;
        let mut truncated = self.parts.len() > 128;
        let parts = self
            .parts
            .iter()
            .rev()
            .take(128)
            .filter_map(|part| {
                let body = match &part.body {
                    PartBody::Output(ash_core::ItemBody::Message { .. }) => {
                        let Some(text) = part.body.text() else {
                            truncated = true;
                            return None;
                        };
                        TemporaryBody::Text(preview_tail(text, &mut budget, &mut truncated))
                    }
                    PartBody::Output(ash_core::ItemBody::Reasoning { text, .. }) => {
                        TemporaryBody::Reasoning(preview_tail(text, &mut budget, &mut truncated))
                    }
                    PartBody::Output(ash_core::ItemBody::Tool { name, progress, .. }) => {
                        TemporaryBody::Tool {
                            name: preview_tail(name, &mut budget, &mut truncated),
                            finished: matches!(progress, ToolProgress::Finished { .. }),
                        }
                    }
                    PartBody::Output(ash_core::ItemBody::Summary { progress }) => {
                        TemporaryBody::Summary {
                            finished: !matches!(progress, ash_core::ItemSummary::Running { .. }),
                        }
                    }
                    _ => return None,
                };
                Some(TemporaryPart {
                    part_id: part.id,
                    body,
                })
            })
            .collect::<Vec<_>>();
        (
            parts.into_iter().rev().collect::<Vec<_>>().into(),
            truncated,
        )
    }

    fn validate(&self, part: &Part) -> Result<(), AppError> {
        if let Some(old) = self.parts.iter().find(|old| old.id == part.id) {
            parts::validate_part_update(old, part, self.ended.contains(&part.id))?;
        }
        Ok(())
    }

    fn validate_stage(&self, parts: &[Part]) -> Result<(), AppError> {
        parts::validate_stage_order(&self.parts, parts)?;
        for part in parts {
            self.validate(part)?;
        }
        Self::bounded(parts)
    }

    fn bounded(parts: &[Part]) -> Result<(), AppError> {
        if parts
            .iter()
            .map(Part::byte_len)
            .fold(0usize, usize::saturating_add)
            > MAX_TEMPORARY_BYTES
        {
            Err(AppError::PayloadTooLarge)
        } else {
            Ok(())
        }
    }

    fn put(&mut self, part: Part) -> Result<(), AppError> {
        if !part.is_valid() {
            return Err(AppError::Conflict);
        }
        self.validate(&part)?;
        let index = self.parts.iter().position(|old| old.id == part.id);
        let bytes = self
            .bytes
            .saturating_sub(index.map_or(0, |i| self.parts[i].byte_len()))
            .saturating_add(part.byte_len());
        if bytes > MAX_TEMPORARY_BYTES {
            return Err(AppError::PayloadTooLarge);
        }
        if matches!(
            part.body,
            PartBody::Output(ash_core::ItemBody::Tool {
                progress: ToolProgress::Finished { .. },
                ..
            })
        ) {
            self.ended.insert(part.id);
        }
        match index {
            Some(index) => self.parts[index] = part,
            None => self.parts.push(part),
        }
        self.bytes = bytes;
        Ok(())
    }

    fn apply(&mut self, change: engine::PartChange) -> Result<(), AppError> {
        match change {
            engine::PartChange::Clear => *self = Self::default(),
            engine::PartChange::Put(part) => self.put(*part)?,
            engine::PartChange::Append { part_id, text } => {
                if self.ended.contains(&part_id) {
                    return Err(AppError::Conflict);
                }
                if self.bytes.saturating_add(text.len()) > MAX_TEMPORARY_BYTES {
                    return Err(AppError::PayloadTooLarge);
                }
                let part = self
                    .parts
                    .iter_mut()
                    .find(|part| part.id == part_id)
                    .ok_or(AppError::Conflict)?;
                self.bytes += text.len();
                part.body
                    .stream_text_mut()
                    .ok_or(AppError::Conflict)?
                    .push_str(&text);
            }
            engine::PartChange::FinishReasoning {
                part_id,
                elapsed_seconds,
            } => {
                if self.ended.contains(&part_id) {
                    return Err(AppError::Conflict);
                }
                let part = self
                    .parts
                    .iter_mut()
                    .find(|part| part.id == part_id)
                    .ok_or(AppError::Conflict)?;
                let PartBody::Output(ash_core::ItemBody::Reasoning {
                    elapsed_seconds: elapsed,
                    ..
                }) = &mut part.body
                else {
                    return Err(AppError::Conflict);
                };
                *elapsed = elapsed_seconds;
                self.ended.insert(part_id);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::{CommitRequest, EngineEvent, PartChange};
    use tokio::sync::oneshot;

    fn host() -> Host {
        Host::new(TurnId::new(), watch::channel(Observation::default()).0)
    }
    fn text(value: &str) -> Part {
        Part::text(value)
    }
    fn tool() -> Part {
        Part::new(ash_core::ItemBody::Tool {
            name: "test".into(),
            call_id: ash_core::ToolCallId::new(),
            preview: Default::default(),
            progress: ToolProgress::Preparing {
                input_text: "{}".into(),
            },
        })
    }
    fn stage(host: &mut Host, parts: Vec<Part>) -> Result<(), AppError> {
        host.handle(
            EngineEvent::Stage {
                turn_id: host.turn_id,
                parts: parts.into(),
            },
            &CancellationToken::new(),
        )
    }

    #[test]
    fn initial_input_acknowledgement_checks_execution_and_cancellation() {
        let mut host = host();
        let cancellation = CancellationToken::new();
        let (reply, received) = oneshot::channel();
        host.handle(
            EngineEvent::AcceptInput {
                turn_id: host.turn_id,
                reply,
            },
            &cancellation,
        )
        .unwrap();
        assert!(matches!(received.blocking_recv(), Ok(Ok(()))));

        let (reply, received) = oneshot::channel();
        host.handle(
            EngineEvent::AcceptInput {
                turn_id: TurnId::new(),
                reply,
            },
            &cancellation,
        )
        .unwrap();
        assert!(matches!(
            received.blocking_recv(),
            Ok(Err(AshError::App(AppError::Conflict)))
        ));

        cancellation.cancel();
        let (reply, received) = oneshot::channel();
        host.handle(
            EngineEvent::AcceptInput {
                turn_id: host.turn_id,
                reply,
            },
            &cancellation,
        )
        .unwrap();
        assert!(matches!(
            received.blocking_recv(),
            Ok(Err(AshError::Cancelled))
        ));
    }

    #[test]
    fn staging_rejects_duplicate_ids_unfinished_tools_and_reordered_parts_without_installing() {
        let mut host = host();
        let first = text("one");
        let second = text("two");
        host.temporary.put(first.clone()).unwrap();
        host.temporary.put(second.clone()).unwrap();
        assert!(stage(&mut host, vec![first.clone(), first.clone()]).is_err());
        assert!(stage(&mut host, vec![tool()]).is_err());
        assert!(stage(&mut host, vec![second.clone(), first.clone()]).is_err());
        assert_eq!(host.temporary.parts, vec![first, second]);
        assert!(host.staged.is_none());
        assert!(host.confirmed.is_empty());
    }

    #[test]
    fn completed_parts_cannot_change_kind_body_or_tool_identity() {
        let mut temporary = Temporary::default();
        let mut value = tool();
        if let PartBody::Output(ash_core::ItemBody::Tool { progress, .. }) = &mut value.body {
            *progress = ToolProgress::Finished {
                input: serde_json::json!({}),
                result: Ok("result".into()),
            };
        }
        temporary.put(value.clone()).unwrap();
        let mut changed = value.clone();
        changed.body = Part::text("replacement").body;
        assert!(temporary.validate_stage(&[changed]).is_err());
        if let PartBody::Output(ash_core::ItemBody::Tool { name, .. }) = &mut value.body {
            *name = "other".into();
        }
        assert!(temporary.validate_stage(&[value]).is_err());
    }

    #[test]
    fn reasoning_end_prevents_append_or_later_replacement() {
        let mut temporary = Temporary::default();
        let value = Part::new(ash_core::ItemBody::Reasoning {
            text: "thought".into(),
            elapsed_seconds: 0,
        });
        temporary.put(value.clone()).unwrap();
        temporary
            .apply(PartChange::FinishReasoning {
                part_id: value.id,
                elapsed_seconds: 1,
            })
            .unwrap();
        assert!(temporary
            .apply(PartChange::Append {
                part_id: value.id,
                text: "late".into()
            })
            .is_err());
        assert!(temporary.put(value).is_err());
    }

    #[test]
    fn rejected_commit_does_not_install_or_erase_temporary_and_checks_usage() {
        let mut host = host();
        let part = text("one");
        host.temporary.put(part.clone()).unwrap();
        stage(&mut host, vec![part.clone()]).unwrap();
        assert!(host.commit(host.turn_id, &[], Usage::default()).is_err());
        assert!(host.confirmed.is_empty());
        assert_eq!(host.temporary.parts, vec![part.clone()]);
        host.usage.input_tokens = 3;
        stage(&mut host, vec![part.clone()]).unwrap();
        assert!(host
            .commit(host.turn_id, &[part.id], Usage::default())
            .is_err());
        assert!(host.confirmed.is_empty());
        stage(&mut host, vec![part.clone()]).unwrap();
        host.commit(host.turn_id, &[part.id], host.usage).unwrap();
        assert_eq!(host.confirmed, vec![part.clone()]);
        assert!(stage(&mut host, vec![part]).is_err());
    }

    #[tokio::test]
    async fn stage_failure_is_sticky_and_returns_typed_error_to_pending_commit() {
        let host = host();
        let id = host.turn_id;
        let (sender, receiver) = engine::channel(4);
        let cancellation = CancellationToken::new();
        let (reply, result) = oneshot::channel();
        sender
            .send(EngineEvent::Stage {
                turn_id: id,
                parts: vec![tool()].into(),
            })
            .await
            .unwrap();
        sender
            .send(EngineEvent::Commit(CommitRequest {
                turn_id: id,
                part_ids: vec![],
                usage: Usage::default(),
                reply,
            }))
            .await
            .unwrap();
        drop(sender);
        let (parts, error) = host
            .serve(receiver, &CancellationToken::new(), &cancellation)
            .await;
        assert!(parts.is_empty());
        assert_eq!(error, Some(AppError::Conflict));
        assert!(cancellation.is_cancelled());
        assert!(matches!(
            result.await.unwrap(),
            Err(AshError::App(AppError::Conflict))
        ));
    }

    #[tokio::test]
    async fn closed_host_drops_pending_control_reply_without_hanging() {
        let host = host();
        let (sender, receiver) = engine::channel(2);
        let (reply, result) = oneshot::channel();
        sender
            .send(EngineEvent::Inspect {
                turn_id: host.turn_id,
                reply,
            })
            .await
            .unwrap();
        let closed = CancellationToken::new();
        closed.cancel();
        host.serve(receiver, &closed, &CancellationToken::new())
            .await;
        assert!(result.await.is_err());
    }

    #[test]
    fn preview_omits_tool_bodies_and_image_data() {
        let mut temporary = Temporary::default();
        let mut value = tool();
        if let PartBody::Output(ash_core::ItemBody::Tool { progress, .. }) = &mut value.body {
            *progress = ToolProgress::Finished {
                input: serde_json::json!({"secret":"private"}),
                result: Ok("private output".repeat(100_000).into()),
            };
        }
        temporary.put(value).unwrap();
        temporary
            .put(Part::new(Part::assistant_message(
                ash_core::MessageContent::Image {
                    media_type: "image/png".into(),
                    data: vec![0; 1024].into(),
                    alt: None,
                },
            )))
            .unwrap();
        let (parts, _) = temporary.preview();
        assert_eq!(parts.len(), 1);
        assert!(
            matches!(&parts[0].body, TemporaryBody::Tool { name, finished: true } if name == "test")
        );
    }
}
