//! Engine host for one admitted execution. Runtime owns the task through
//! completion. Cancellation lets the host settle visible output before exit.

use crate::{
    session::{
        ClaimedInput, CompletedTool, Cut, ExecutionOutcome, LiveCompactionCompletion, ProviderAtom,
        ProviderResponse, ReasoningProgress, SessionOwner,
    },
    session_publication::{BranchScope, ErrorInfo, ExecutionId, Position, RetryState},
    storage::{Result, Store},
};
use ash_agent::{
    engine::{self, EngineEvent, PartChange},
    Agent,
};
use ash_core::{
    AppError, AshError, CancellationToken, Input, ItemBody, ItemId, ItemSummary, MessageKind,
    ModelClient, ModelContext, Part, PartBody, ProtocolError, SessionId, StopReason, ToolProgress,
    TurnCursor, TurnId, TurnResult,
};
use rusqlite::Connection;
use std::sync::Arc;

pub(crate) struct ConfiguredSources {
    pub tool_mode: ash_agent::ToolMode,
    pub tools: Vec<Arc<dyn ash_core::Tool>>,
    pub prompt: ash_agent::PromptContext,
    pub extensions: Vec<Arc<dyn ash_core::Extension>>,
}

pub(crate) struct ExecutionRequest {
    pub root_id: SessionId,
    pub route: String,
    pub config: ash_agent::AgentConfig,
    pub tool: Option<Arc<dyn ash_core::Tool>>,
    pub host_tools: Option<(crate::HostTools, crate::host_tools::Endpoint)>,
    pub child_models: Option<crate::models::SharedCatalog>,
    pub configured_sources: Option<ConfiguredSources>,
    pub context_window: usize,
    pub limits: engine::Limits,
}

pub(crate) struct AdmittedText {
    pub attempt: u8,
    script_store: engine::ScriptStore,
    pub execution: ExecutionId,
    pub cancellation: CancellationToken,
    scope: BranchScope,
    position: Position,
    source_item: ItemId,
    input: Input,
    prefix: ModelContext,
}

pub(crate) async fn admit(
    store: &Store,
    scope: BranchScope,
    admit: impl FnOnce(
            &mut Connection,
            &mut SessionOwner,
        ) -> Result<(ExecutionId, ClaimedInput, Input, ModelContext)>
        + Send
        + 'static,
) -> Result<AdmittedText> {
    store
        .with_session(scope, move |c, session| {
            let (execution, claim, input, prefix) = admit(c, session)?;
            Ok(AdmittedText {
                attempt: match claim.source {
                    crate::session_publication::InputSource::Plugin { attempt } => attempt,
                    _ => 0,
                },
                script_store: session.script_store.clone(),
                execution,
                cancellation: session.cancellation(),
                scope,
                position: claim.position,
                source_item: claim.id,
                input,
                prefix,
            })
        })
        .await
}

pub(crate) async fn run(
    store: Store,
    model: Arc<dyn ModelClient>,
    request: ExecutionRequest,
    admitted: AdmittedText,
) -> Result<(ExecutionId, ExecutionOutcome)> {
    let ExecutionRequest {
        root_id,
        route,
        config,
        tool,
        host_tools,
        child_models,
        configured_sources,
        context_window,
        limits,
    } = request;
    let AdmittedText {
        attempt: _,
        script_store,
        execution,
        cancellation,
        scope,
        position,
        source_item,
        input,
        prefix,
    } = admitted;
    let requested_stop = cancellation;
    let cancellation = requested_stop.child_token();
    // The engine still names its private identity TurnId. No Turn row is read
    // or persisted, and this is the exact same UUID as the flat execution.
    let turn_id = TurnId::from(execution.0);
    let (sender, receiver) = engine::channel(16);
    let mut tools: Vec<_> = tool.into_iter().collect();
    if let Some((host_tools, endpoint)) = host_tools {
        let bound = host_tools.bind(crate::host_tools::Binding {
            store: store.clone(),
            source: crate::ChildSource {
                scope,
                item: source_item,
            },
            execution,
            root: root_id,
            route: Arc::from(route.as_str()),
            child_models,
            endpoint,
        });
        match bound {
            Ok(bound) => tools.extend(bound),
            Err(_) => {
                let finish = store
                    .finish_execution(
                        scope,
                        execution,
                        ExecutionOutcome::Failed(ErrorInfo::ExecutionFailed),
                        Default::default(),
                        false,
                        requested_stop,
                    )
                    .await?;
                return Ok((execution, finish));
            }
        }
    }
    let has_baseline = prefix.baseline().is_some();
    let agent = if let Some(sources) = configured_sources {
        tools.extend(sources.tools);
        Agent::from_config(config, tools)
            .with_tool_mode(sources.tool_mode)
            .with_prompt_context(sources.prompt)
            .with_extensions(sources.extensions)
    } else {
        Agent::from_config(config, tools)
    };
    let run = engine::run_with_failure(
        model,
        agent.with_max_context_tokens(context_window),
        engine::ExecutionContext {
            model: prefix.with_current(input, vec![]),
            compaction: None,
        },
        engine::Execution {
            session_id: scope.session_id,
            kind: MessageKind::Normal,
            events: engine::Events::new(turn_id, route, sender.clone())
                .with_script_store(script_store)
                .with_inbox()
                .with_reported_retries()
                .with_unconfirmed_truncation()
                .with_confirmed_prefix_compaction()
                .with_request_byte_limits(
                    crate::session::MAX_EXECUTION_CONTEXT_BYTES,
                    crate::session::MAX_PROVIDER_REQUEST_BYTES,
                ),
            committer: engine::Committer::new(turn_id, sender),
            cancellation: cancellation.clone(),
            limits,
        },
    );
    let host = Host {
        store,
        scope,
        root_id,
        execution,
        input: position,
        cancellation,
        requested_stop,
        output: Vec::new(),
        unsupported: false,
        has_baseline,
        accepted_input: false,
        staged: None,
        inbox_part: None,
        confirmed_tool: None,
        committed_usage: Default::default(),
        live_compaction: None,
    };
    let (report, host_result) = tokio::join!(run, host.serve(receiver));
    let host = host_result?;
    host.check(report.outcome.turn_id)?;
    let finish = if host.unsupported {
        ExecutionOutcome::Failed(ErrorInfo::ExecutionFailed)
    } else {
        match report.outcome.result {
            TurnResult::Stopped(StopReason::EndTurn) | TurnResult::Yielded => {
                ExecutionOutcome::Done
            }
            TurnResult::Stopped(StopReason::MaxTokens) => ExecutionOutcome::MaxTokens,
            TurnResult::Cancelled => ExecutionOutcome::Cancelled,
            TurnResult::Truncated | TurnResult::Interrupted => {
                ExecutionOutcome::Failed(ErrorInfo::Interrupted)
            }
            TurnResult::Failed(_) => {
                ExecutionOutcome::Failed(public_failure(report.error.as_ref()))
            }
            TurnResult::Stopped(StopReason::Other(_)) => {
                ExecutionOutcome::Failed(ErrorInfo::ExecutionFailed)
            }
        }
    };
    Ok((execution, host.finish(finish, report.outcome.usage).await?))
}

fn public_failure(error: Option<&AshError>) -> ErrorInfo {
    match error {
        Some(AshError::Config(error)) if error.is::<engine::ModelCapacityTimeout>() => {
            ErrorInfo::Timeout
        }
        Some(AshError::Protocol(
            ProtocolError::Request(_)
            | ProtocolError::RateLimited { .. }
            | ProtocolError::Upstream {
                status: 500..=599, ..
            },
        )) => ErrorInfo::ProviderUnavailable,
        _ => ErrorInfo::ExecutionFailed,
    }
}

struct Host {
    store: Store,
    scope: BranchScope,
    root_id: SessionId,
    execution: ExecutionId,
    input: Position,
    cancellation: CancellationToken,
    requested_stop: CancellationToken,
    output: Vec<Part>,
    unsupported: bool,
    has_baseline: bool,
    accepted_input: bool,
    staged: Option<Arc<[Part]>>,
    inbox_part: Option<Part>,
    confirmed_tool: Option<ToolBoundary>,
    committed_usage: ash_core::Usage,
    live_compaction: Option<(ItemId, ItemId)>,
}

struct ToolBoundary {
    response_end: ItemId,
    cut: Cut,
    through: Position,
}

impl Host {
    async fn serve(mut self, mut receiver: engine::Receiver) -> Result<Self> {
        while let Some(event) = receiver.recv().await {
            if let Err(error) = self.handle(event).await {
                self.cancellation.cancel();
                return Err(error);
            }
        }
        Ok(self)
    }

    fn check(&self, turn: TurnId) -> Result<()> {
        if turn != TurnId::from(self.execution.0) {
            return Err(AppError::Conflict.into());
        }
        Ok(())
    }

    async fn handle(&mut self, event: EngineEvent) -> Result<()> {
        match event {
            EngineEvent::Retry {
                turn_id,
                attempt,
                reply,
            } => {
                let result = match self.check(turn_id) {
                    Ok(()) => self.retry(attempt).await,
                    Err(error) => Err(error),
                };
                acknowledge(reply, result)?;
            }
            EngineEvent::AcceptInput { turn_id, reply } => {
                let at = self.input;
                let result = match self.check(turn_id) {
                    Ok(()) => {
                        self.edit(move |c, owner, execution| {
                            owner.accept_engine_input(c, execution, at)
                        })
                        .await
                    }
                    Err(error) => Err(error),
                };
                self.accepted_input |= result.is_ok();
                acknowledge(reply, result)?;
            }
            EngineEvent::Change {
                turn_id, changes, ..
            } => {
                self.check(turn_id)?;
                for change in changes {
                    if self.cancellation.is_cancelled() {
                        break;
                    }
                    match self.apply(change).await {
                        Err(AshError::Cancelled) => break,
                        result => result?,
                    }
                }
            }
            EngineEvent::Inspect { turn_id, reply } => {
                let result = self
                    .check(turn_id)
                    .and_then(|()| check_cancel(&self.cancellation))
                    .and_then(|()| self.inspect_output());
                acknowledge(reply, result)?;
            }
            EngineEvent::Stage { turn_id, parts } => {
                self.check(turn_id)?;
                if self.staged.is_some() {
                    return Err(AppError::Conflict.into());
                }
                self.staged = Some(parts);
            }
            EngineEvent::Commit(request) => {
                let result = self
                    .commit(request.turn_id, &request.part_ids, request.usage)
                    .await;
                acknowledge(request.reply, result)?;
            }
            EngineEvent::Tool { turn_id, part } => {
                self.check(turn_id)?;
                if !self.cancellation.is_cancelled() {
                    match self.tool_progress(*part).await {
                        Err(AshError::Cancelled) => {}
                        result => result?,
                    }
                }
            }
            EngineEvent::Script {
                turn_id,
                parent,
                input,
            } => {
                self.check(turn_id)?;
                let parent = ItemId::from(uuid::Uuid::from(parent));
                match self
                    .edit(move |c, owner, execution| {
                        owner.script_message(c, execution, parent, input)
                    })
                    .await
                {
                    Err(AshError::Cancelled) => {}
                    result => result?,
                }
            }
            EngineEvent::Inbox { turn_id, reply } => {
                let result = match self.check(turn_id) {
                    Ok(()) => {
                        self.edit(|c, owner, execution| owner.reserve_inbox(c, execution))
                            .await
                    }
                    Err(error) => Err(error),
                };
                if let Ok(Some(batch)) = &result {
                    self.inbox_part = Some(batch.part());
                }
                acknowledge(reply, result)?;
            }
            EngineEvent::CloseInbox { turn_id, reply } => {
                let result = match self.check(turn_id) {
                    Ok(()) => {
                        self.edit(|_, owner, execution| owner.close_inbox(execution))
                            .await
                    }
                    Err(error) => Err(error),
                };
                acknowledge(reply, result)?;
            }
        }
        Ok(())
    }

    fn has_tools(&self) -> bool {
        self.output.iter().any(is_tool)
    }

    fn has_private_output(&self) -> bool {
        self.output.iter().any(|part| part.provider.is_some())
    }

    fn inspect_output(&mut self) -> Result<Vec<Part>> {
        let (atoms, public_atoms) = response_atoms(&self.output);
        if ProviderAtom::check_batch(&atoms, public_atoms).is_err() {
            self.reject_output();
            return Err(AshError::Cancelled);
        }
        Ok(self.output.clone())
    }

    async fn apply(&mut self, change: PartChange) -> Result<()> {
        match change {
            PartChange::Clear if self.has_tools() || self.has_private_output() => {
                // Retrying an exposed call is outside this fixture's contract.
                self.reject_output();
                Ok(())
            }
            PartChange::Clear => self.settle_output().await,
            PartChange::Put(part)
                if matches!(
                    part.body.output(),
                    Some(ItemBody::Summary {
                        progress: ItemSummary::Running { .. }
                    })
                ) =>
            {
                let id = item_id(&part);
                if part.provider.is_some()
                    || self.live_compaction.is_some()
                    || !self.output.is_empty()
                {
                    return Err(AppError::Conflict.into());
                }
                let &ToolBoundary {
                    response_end,
                    cut,
                    through,
                } = self.confirmed_tool.as_ref().ok_or(AppError::Conflict)?;
                self.edit(move |c, repo, execution| {
                    repo.start_live_compaction(c, execution, id, cut, through)
                })
                .await?;
                self.live_compaction = Some((id, response_end));
                Ok(())
            }
            PartChange::Put(part) if part.provider.is_some() => {
                if !matches!(part.body.output(), Some(ItemBody::Reasoning { text, elapsed_seconds: 0 }) if text.is_empty())
                {
                    self.reject_output();
                } else {
                    self.output.push(*part);
                }
                Ok(())
            }
            PartChange::Put(part) if is_tool(&part) => self.prepare_tool(*part).await,
            PartChange::Put(part)
                if matches!(part.body.output(), Some(ItemBody::Reasoning { .. })) =>
            {
                let Some(ItemBody::Reasoning { text, .. }) = part.body.output() else {
                    return Err(AppError::Conflict.into());
                };
                let text = text.clone();
                let id = item_id(&part);
                self.edit(move |c, repo, execution| repo.start_reasoning(c, execution, id, text))
                    .await?;
                self.output.push(*part);
                Ok(())
            }
            PartChange::Put(part) if assistant_text(&part).is_some() => {
                let text = assistant_text(&part).ok_or(AppError::Conflict)?.to_owned();
                let id = item_id(&part);
                self.edit(move |c, repo, execution| {
                    repo.start_assistant_text(c, execution, id, &text).map(drop)
                })
                .await?;
                self.output.push(*part);
                Ok(())
            }
            PartChange::FinishReasoning {
                part_id,
                elapsed_seconds,
            } => {
                let at = self.part_index(part_id)?;
                let id = item_id(&self.output[at]);
                self.edit(move |_, repo, execution| {
                    repo.progress_reasoning(
                        execution,
                        id,
                        ReasoningProgress::Finish(elapsed_seconds),
                    )
                })
                .await?;
                let PartBody::Output(ItemBody::Reasoning {
                    elapsed_seconds: elapsed,
                    ..
                }) = &mut self.output[at].body
                else {
                    return Err(AppError::Conflict.into());
                };
                *elapsed = elapsed_seconds;
                Ok(())
            }
            PartChange::Append { part_id, text } => self.append(part_id, text).await,
            PartChange::Put(_) => {
                self.reject_output();
                Ok(())
            }
        }
    }

    fn part_index(&self, id: ash_core::PartId) -> Result<usize> {
        Ok(self
            .output
            .iter()
            .position(|part| part.id == id && part.provider.is_none())
            .ok_or(AppError::Conflict)?)
    }

    async fn append(&mut self, part_id: ash_core::PartId, text: String) -> Result<()> {
        let at = self.part_index(part_id)?;
        let part = &self.output[at];
        let id = item_id(part);
        let delta = text.clone();
        if matches!(part.body.output(), Some(ItemBody::Reasoning { .. })) {
            self.edit(move |_, repo, execution| {
                repo.progress_reasoning(execution, id, ReasoningProgress::Append(&delta))
            })
            .await?;
        } else {
            let from = assistant_text(part).ok_or(AppError::Conflict)?.len();
            self.edit(move |_, repo, execution| {
                repo.append_assistant_delta(execution, id, from, &delta)
            })
            .await?;
        }
        self.output[at]
            .body
            .stream_text_mut()
            .ok_or(AppError::Conflict)?
            .push_str(&text);
        Ok(())
    }

    async fn prepare_tool(&mut self, part: Part) -> Result<()> {
        let Some(ItemBody::Tool {
            call_id,
            name,
            preview,
            progress: ToolProgress::Preparing { .. },
        }) = part.body.output()
        else {
            return Err(AppError::Conflict.into());
        };
        if name.is_empty() || call_id.as_str().is_empty() || self.output.iter().any(|part| {
            matches!(part.body.output(), Some(ItemBody::Tool { call_id: previous, .. }) if previous == call_id)
        }) {
            self.reject_output();
            return Ok(());
        }
        let id = item_id(&part);
        let call_id = call_id.clone();
        let name = Arc::from(name.as_str());
        let description = preview.summary().into();
        let parent_tool_id = part
            .parent_tool_id
            .map(|parent| ItemId::from(uuid::Uuid::from(parent)));
        let start = crate::session::ToolStart {
            id,
            parent_tool_id,
            call_id,
            name,
            preview: description,
        };
        self.edit(move |c, repo, execution| repo.start_tool(c, execution, start))
            .await?;
        self.output.push(part);
        Ok(())
    }

    async fn tool_progress(&mut self, part: Part) -> Result<()> {
        let saved_index = self.part_index(part.id)?;
        let saved = &self.output[saved_index];
        let (
            Some(ItemBody::Tool {
                name,
                call_id,
                progress,
                ..
            }),
            Some(ItemBody::Tool {
                name: old_name,
                call_id: old_call,
                progress: old,
                ..
            }),
        ) = (part.body.output(), saved.body.output())
        else {
            return Err(AppError::Conflict.into());
        };
        if part.parent_tool_id != saved.parent_tool_id
            || part.provider.is_some()
            || name != old_name
            || call_id != old_call
        {
            return Err(AppError::Conflict.into());
        }
        match (old, progress) {
            (ToolProgress::Preparing { .. }, ToolProgress::Running { input }) => {
                let (id, input) = (item_id(&part), input.clone());
                self.edit(move |_, repo, execution| repo.run_tool(execution, id, input))
                    .await?;
            }
            (ToolProgress::Running { input: original }, ToolProgress::Finished { input, .. })
                if original == input => {}
            _ => return Err(AppError::Conflict.into()),
        }
        self.output[saved_index] = part;
        Ok(())
    }

    fn reject_output(&mut self) {
        self.unsupported = true;
        self.cancellation.cancel();
    }

    async fn retry(&mut self, attempt: engine::RetryAttempt) -> Result<bool> {
        check_cancel(&self.cancellation)?;
        // A confirmed tool batch is part of the existing prepared context;
        // only an unresolved proposal or provider-dependent tail vetoes retry.
        if self.has_tools() || self.has_private_output() || self.staged.is_some() {
            return Ok(false);
        }
        let retry = RetryState {
            attempt: attempt.attempt,
            max_attempts: attempt.max_attempts,
            error: match attempt.cause {
                engine::RetryCause::ProviderUnavailable => ErrorInfo::ProviderUnavailable,
                engine::RetryCause::Truncated => ErrorInfo::Interrupted,
            },
        };
        self.edit(move |c, repo, execution| repo.retry_attempt(c, execution, retry))
            .await?;
        self.output.clear();
        Ok(true)
    }

    async fn settle_output(&mut self) -> Result<()> {
        self.edit(move |c, repo, execution| repo.settle_output(c, execution))
            .await?;
        self.output.clear();
        Ok(())
    }

    async fn commit(
        &mut self,
        turn: TurnId,
        ids: &[ash_core::PartId],
        usage: ash_core::Usage,
    ) -> Result<Arc<[Part]>> {
        self.check(turn)?;
        check_cancel(&self.cancellation)?;
        let parts = self.staged.take().ok_or(AppError::Conflict)?;
        if !parts.iter().map(|part| part.id).eq(ids.iter().copied()) {
            return Err(AppError::Conflict.into());
        }
        if self.output.is_empty() && parts.first().is_some_and(|p| p.parent_tool_id.is_some()) {
            let background = parts.clone();
            self.edit(move |c, owner, execution| {
                owner.confirm_background(c, execution, &background)
            })
            .await?;
            self.confirmed_tool = None;
            return Ok(parts);
        }
        if self.live_compaction.is_some() {
            self.commit_live_compaction(&parts).await?;
            return Ok(parts);
        }
        if let Some((part, updates)) = parts.split_first() {
            if let PartBody::Received { input_ids } = &part.body {
                if !self.accepted_input || self.inbox_part.as_ref() != Some(part) {
                    return Err(AppError::Conflict.into());
                }
                let context = if updates.is_empty() {
                    None
                } else {
                    Some(update_batch(updates).ok_or_else(|| {
                        self.reject_output();
                        AshError::Cancelled
                    })?)
                };
                let inputs = input_ids.clone();
                self.edit(move |c, owner, execution| {
                    owner.accept_inbox(c, execution, &inputs, context)
                })
                .await?;
                self.inbox_part = None;
                return Ok(parts);
            }
        }
        let has_context = parts.iter().any(|part| {
            matches!(
                part.body.output(),
                Some(ItemBody::ContextBaseline { .. } | ItemBody::Context { .. })
            )
        });
        if has_context && !self.accepted_input {
            self.commit_initial_context(&parts).await?;
            return Ok(parts);
        }
        if self.accepted_input && (has_context || self.output.is_empty()) {
            if self.output.is_empty() && self.inbox_part.is_none() {
                if let Some(update) = update_batch(&parts) {
                    self.edit(move |c, owner, execution| {
                        owner.confirm_standalone_context(c, execution, update)
                    })
                    .await?;
                    self.confirmed_tool = None;
                    return Ok(parts);
                }
            }
            if has_context {
                self.confirm_context_rejection(&parts, usage).await?;
                self.committed_usage = usage;
                return Ok(parts);
            }
        }
        self.confirm_response(&parts, usage).await?;
        self.committed_usage = usage;
        Ok(parts)
    }

    async fn commit_initial_context(&mut self, parts: &[Part]) -> Result<()> {
        use crate::storage::session::context::Effect;

        if self.accepted_input
            || !self.output.is_empty()
            || parts.iter().any(|part| part.provider.is_some())
        {
            self.reject_output();
            return Err(AshError::Cancelled);
        }
        let first = parts.first().ok_or(AppError::Conflict)?;
        let id = item_id(first);
        let effect = match (first.body.output(), parts) {
            (Some(ItemBody::ContextBaseline { values, system }), [_])
                if !self.has_baseline
                    && values.is_empty()
                    && system == &ash_core::render_system(&[]) =>
            {
                // An empty initial baseline is derived by replay when needed.
                self.has_baseline = true;
                return Ok(());
            }
            (Some(ItemBody::ContextBaseline { values, system }), [_]) if !self.has_baseline => {
                Effect::Baseline {
                    values: values.clone(),
                    system: system.clone(),
                }
            }
            (Some(ItemBody::Context { .. }), _) => {
                let Some(updates) = context_updates(parts) else {
                    self.reject_output();
                    return Err(AshError::Cancelled);
                };
                Effect::updates(updates)
            }
            _ => {
                self.reject_output();
                return Err(AshError::Cancelled);
            }
        };
        let input = self.input;
        match self
            .edit(move |c, repo, execution| {
                repo.confirm_initial_context(c, execution, input, id, effect)
            })
            .await
        {
            Ok(()) => {
                self.has_baseline = true;
                Ok(())
            }
            Err(AshError::App(AppError::PayloadTooLarge | AppError::Forbidden)) => {
                self.reject_output();
                Err(AshError::Cancelled)
            }
            Err(error) => Err(error),
        }
    }

    async fn confirm_context_rejection(
        &mut self,
        parts: &[Part],
        usage: ash_core::Usage,
    ) -> Result<()> {
        let (output, trailer) = parts
            .split_at_checked(self.output.len())
            .ok_or(AppError::Conflict)?;
        let (end, updates) = trailer.split_first().ok_or(AppError::Conflict)?;
        let Some(ItemBody::ResponseEnd { budget }) =
            end.body.output().filter(|_| end.provider.is_none())
        else {
            return Err(AppError::Conflict.into());
        };
        let update = update_batch(updates)
            .filter(|value| value.reset_continuation && !value.records.is_empty())
            .ok_or(AppError::Conflict)?;
        let rejected = rejected_tools(&self.output, output)?;
        let (atoms, _) = response_atoms(output);
        let response = ProviderResponse {
            usage_delta: self.usage_delta(usage)?,
            id: item_id(end),
            atoms,
            reset: false,
            ends_response: true,
            budget: budget.clone(),
        };
        self.edit(move |c, repo, execution| {
            repo.confirm_rejected_response(c, execution, &rejected, response, update)
        })
        .await?;
        self.confirmed_tool = None;
        self.output.clear();
        Ok(())
    }

    async fn confirm_response(&mut self, parts: &[Part], usage: ash_core::Usage) -> Result<()> {
        let (output, trailer) = parts
            .split_at_checked(self.output.len())
            .ok_or(AppError::Conflict)?;
        if output != self.output {
            if self.output.iter().any(|part| {
                matches!(
                    part.body.output(),
                    Some(ItemBody::Tool {
                        progress: ToolProgress::Preparing { .. } | ToolProgress::Running { .. },
                        ..
                    })
                )
            }) {
                // At a length limit the engine may discard an unexecuted proposal.
                self.reject_output();
                return Err(AshError::Cancelled);
            }
            return Err(AppError::Conflict.into());
        }
        let is_end = |part: &Part| {
            part.provider.is_none()
                && matches!(part.body.output(), Some(ItemBody::ResponseEnd { .. }))
        };
        let is_reset = |part: &Part| {
            part.provider.is_none()
                && matches!(part.body.output(), Some(ItemBody::ContinuationReset))
        };
        let (boundary, ends_response, reset) = match trailer {
            [end] if is_end(end) => (end, true, false),
            [end, reset] if is_end(end) && is_reset(reset) => (end, true, true),
            [reset] if output.is_empty() && is_reset(reset) => (reset, false, true),
            _ => return Err(AppError::Conflict.into()),
        };
        let results = output
            .iter()
            .filter(|part| is_tool(part))
            .map(finished_tool)
            .collect::<std::result::Result<Vec<_>, AppError>>()?;
        let tool_boundary = !results.is_empty() && ends_response && !reset;
        let (atoms, _) = response_atoms(output);
        let budget = match boundary.body.output() {
            Some(ItemBody::ResponseEnd { budget }) => budget.clone(),
            _ => None,
        };
        let response = ProviderResponse {
            usage_delta: self.usage_delta(usage)?,
            id: item_id(boundary),
            atoms,
            reset,
            ends_response,
            budget,
        };
        let (cut, through) = self
            .edit(move |c, repo, execution| repo.confirm_response(c, execution, &results, response))
            .await?;
        self.confirmed_tool = through
            .filter(|_| tool_boundary)
            .map(|through| ToolBoundary {
                response_end: item_id(boundary),
                cut,
                through,
            });
        self.output.clear();
        Ok(())
    }

    async fn commit_live_compaction(&mut self, parts: &[Part]) -> Result<()> {
        let (id, response_end) = self.live_compaction.ok_or(AppError::Conflict)?;
        let (part, tail) = parts.split_first().ok_or(AppError::Conflict)?;
        if item_id(part) != id || parts.iter().any(|part| part.provider.is_some()) {
            return Err(AppError::Conflict.into());
        }
        let Some(ItemBody::Summary { progress }) = part.body.output() else {
            return Err(AppError::Conflict.into());
        };
        let completed = match (progress, tail) {
            (
                ItemSummary::Finished {
                    text,
                    covered: TurnCursor::ThroughItem { turn_id, item_id },
                    ..
                },
                [baseline],
            ) if *turn_id == TurnId::from(self.execution.0) && *item_id == response_end => {
                let Some(ItemBody::ContextBaseline { values, system }) = baseline.body.output()
                else {
                    return Err(AppError::Conflict.into());
                };
                LiveCompactionCompletion::Finished {
                    text: text.clone(),
                    values: values.clone(),
                    system: system.clone(),
                }
            }
            (ItemSummary::Failed { .. }, []) => LiveCompactionCompletion::Failed,
            (ItemSummary::Cancelled { .. }, []) => LiveCompactionCompletion::Cancelled,
            _ => return Err(AppError::Conflict.into()),
        };
        use crate::session_publication::SummaryPhase;
        let expected = match &completed {
            LiveCompactionCompletion::Finished { .. } => SummaryPhase::Finished,
            LiveCompactionCompletion::Failed => SummaryPhase::Failed,
            LiveCompactionCompletion::Cancelled => SummaryPhase::Cancelled,
        };
        let phase = self
            .edit(move |c, repo, execution| repo.finish_live_compaction(c, execution, completed))
            .await?;
        self.live_compaction = None;
        self.confirmed_tool = None;
        if phase != expected {
            return if phase == SummaryPhase::Cancelled {
                Err(AshError::Cancelled)
            } else {
                Err(AppError::Conflict.into())
            };
        }
        self.has_baseline |= phase == SummaryPhase::Finished;
        Ok(())
    }

    async fn edit<T: Send + 'static>(
        &self,
        edit: impl FnOnce(&mut Connection, &mut SessionOwner, ExecutionId) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let execution = self.execution;
        let cancellation = self.cancellation.clone();
        let control = self.store.control.clone();
        let session = self.scope.session_id;
        let root = self.root_id;
        self.store
            .with_session(self.scope, move |c, owner| {
                let flags = control.read();
                if flags.is_stopping_scope(session, root) {
                    cancellation.cancel();
                }
                check_cancel(&cancellation)?;
                edit(c, owner, execution)
            })
            .await
    }

    fn usage_delta(&self, total: ash_core::Usage) -> Result<ash_core::Usage> {
        let previous = self.committed_usage;
        if !total.covers(previous) {
            return Err(AppError::Conflict.into());
        }
        Ok(ash_core::Usage {
            input_tokens: total.input_tokens - previous.input_tokens,
            output_tokens: total.output_tokens - previous.output_tokens,
            generation_ms: total.generation_ms - previous.generation_ms,
        })
    }

    async fn finish(
        self,
        finish: ExecutionOutcome,
        usage: ash_core::Usage,
    ) -> Result<ExecutionOutcome> {
        self.store
            .finish_execution(
                self.scope,
                self.execution,
                finish,
                self.usage_delta(usage)?,
                self.has_private_output(),
                self.requested_stop,
            )
            .await
    }
}

fn is_tool(part: &Part) -> bool {
    matches!(part.body.output(), Some(ItemBody::Tool { .. }))
}

fn finished_tool(part: &Part) -> std::result::Result<CompletedTool, AppError> {
    let Some(ItemBody::Tool {
        preview,
        progress: ToolProgress::Finished { result, .. },
        ..
    }) = part.body.output()
    else {
        return Err(AppError::Conflict);
    };
    Ok(CompletedTool {
        id: item_id(part),
        preview: preview.summary().into(),
        result: result.clone(),
    })
}

fn response_atoms(output: &[Part]) -> (Vec<ProviderAtom>, usize) {
    let mut atoms = Vec::new();
    let mut public = 0;
    for part in output.iter().filter(|part| part.parent_tool_id.is_none()) {
        if let Some(data) = &part.provider {
            atoms.push(ProviderAtom {
                after: public,
                data: data.clone(),
            });
        } else if !matches!(part.body.output(), Some(ItemBody::Reasoning { text, .. }) if text.is_empty())
        {
            public += 1;
        }
    }
    (atoms, public)
}

fn check_cancel(cancellation: &CancellationToken) -> Result<()> {
    if cancellation.is_cancelled() {
        return Err(AshError::Cancelled);
    }
    Ok(())
}

fn acknowledge<T>(reply: tokio::sync::oneshot::Sender<Result<T>>, result: Result<T>) -> Result<()> {
    match result {
        Ok(value) => {
            let _ = reply.send(Ok(value));
            Ok(())
        }
        Err(AshError::Cancelled) => {
            let _ = reply.send(Err(AshError::Cancelled));
            Ok(())
        }
        Err(error) => {
            let kind = match &error {
                AshError::App(kind) => *kind,
                _ => AppError::StorageUnavailable,
            };
            let _ = reply.send(Err(kind.into()));
            Err(error)
        }
    }
}

fn assistant_text(part: &Part) -> Option<&str> {
    if part.provider.is_some() {
        return None;
    }
    part.body.text()
}

fn update_batch(parts: &[Part]) -> Option<crate::storage::session::context::UpdateBatch> {
    use crate::storage::session::context::UpdateBatch;
    let id = item_id(parts.first()?);
    let reset_continuation = parts.last().is_some_and(|part| {
        part.provider.is_none() && matches!(part.body.output(), Some(ItemBody::ContinuationReset))
    });
    let records = context_updates(&parts[..parts.len() - usize::from(reset_continuation)])?;
    Some(UpdateBatch {
        id,
        records,
        reset_continuation,
    })
}

fn rejected_tools(saved: &[Part], confirmed: &[Part]) -> Result<Vec<(ItemId, serde_json::Value)>> {
    let mut rejected = Vec::new();
    for (proposal, actual) in saved.iter().zip(confirmed) {
        let Some(ItemBody::Tool {
            progress: ToolProgress::Preparing { input_text },
            ..
        }) = proposal.body.output()
        else {
            if proposal != actual || is_tool(proposal) {
                return Err(AppError::Conflict.into());
            }
            continue;
        };
        let input: serde_json::Value =
            serde_json::from_str(input_text).map_err(|_| AppError::Conflict)?;
        let mut expected = proposal.clone();
        let Some(ItemBody::Tool { progress, .. }) = expected.body.output_mut() else {
            return Err(AppError::Conflict.into());
        };
        *progress = ToolProgress::Finished {
            input: input.clone(),
            result: Err(engine::TOOL_CONTEXT_CHANGED.into()),
        };
        expected.provider = None;
        if &expected != actual {
            return Err(AppError::Conflict.into());
        }
        rejected.push((item_id(actual), input));
    }
    if rejected.is_empty() {
        return Err(AppError::Conflict.into());
    }
    Ok(rejected)
}

fn context_updates(parts: &[Part]) -> Option<Vec<ash_core::ContextRecord>> {
    parts
        .iter()
        .map(|part| match part.body.output() {
            Some(ItemBody::Context { update }) if part.provider.is_none() => Some(update.clone()),
            _ => None,
        })
        .collect()
}

fn item_id(part: &Part) -> ItemId {
    ItemId::from(uuid::Uuid::from(part.id))
}

#[cfg(test)]
#[path = "live_compaction_tests.rs"]
mod live_compaction_tests;

#[cfg(test)]
#[path = "context_runtime_tests.rs"]
mod context_runtime_tests;
