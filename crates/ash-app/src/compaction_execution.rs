//! Bridge the engine's Summary generation into the session writer. The engine's
//! private Part confirmation here cannot authorize another model request.
use crate::{
    session::{CompactionCompletion, ManualCompact},
    storage::{Result, Store},
};
use ash_agent::{
    engine::{self, EngineEvent},
    Agent,
};
use ash_core::{
    AppError, ItemBody, ItemSummary, MessageKind, ModelClient, Part, SessionId, StopReason, TurnId,
    TurnResult,
};
use std::sync::Arc;

pub(super) async fn run(
    store: Store,
    model: Arc<dyn ModelClient>,
    route: String,
    limits: engine::Limits,
    context_window: usize,
    root: SessionId,
    request: ManualCompact,
) -> Result<crate::session_publication::SummaryPhase> {
    let ManualCompact {
        execution,
        scope,
        model: model_id,
        plan,
        cancellation,
    } = request;
    let covered = plan.covered;
    let turn = TurnId::from(execution.0);
    let (sender, mut receiver) = engine::channel(8);
    let run = engine::run_with_failure(
        model,
        Agent::new(model_id, vec![]).with_max_context_tokens(context_window),
        engine::ExecutionContext {
            model: plan.prefix.clone(),
            compaction: Some(plan),
        },
        engine::Execution {
            session_id: scope.session_id,
            kind: MessageKind::Compaction,
            events: engine::Events::new(turn, route, sender.clone()).with_request_byte_limits(
                crate::session::MAX_EXECUTION_CONTEXT_BYTES,
                crate::session::MAX_PROVIDER_REQUEST_BYTES,
            ),
            committer: engine::Committer::new(turn, sender),
            cancellation: cancellation.clone(),
            limits,
        },
    );
    let collect = async move {
        let mut staged: Option<Arc<[Part]>> = None;
        let mut summary = None;
        while let Some(event) = receiver.recv().await {
            match event {
                EngineEvent::Change { turn_id, .. } if turn_id == turn => {}
                EngineEvent::Stage { turn_id, parts }
                    if turn_id == turn && staged.is_none() && summary.is_none() =>
                {
                    staged = Some(parts)
                }
                EngineEvent::Commit(request) if request.turn_id == turn => {
                    let parts = staged.take().ok_or(AppError::Conflict)?;
                    if !parts.iter().map(|part| part.id).eq(request.part_ids) {
                        return Err(AppError::Conflict);
                    }
                    let progress = match parts.as_ref() {
                        [part, baseline]
                            if part.provider.is_none()
                                && baseline.provider.is_none()
                                && matches!(
                                    baseline.body.output(),
                                    Some(ItemBody::ContextBaseline { .. })
                                ) =>
                        {
                            match part.body.output() {
                                Some(ItemBody::Summary {
                                    progress:
                                        ItemSummary::Finished {
                                            text,
                                            covered: actual,
                                            ..
                                        },
                                }) if *actual == covered => Some(text.clone()),
                                _ => return Err(AppError::Conflict),
                            }
                        }
                        [part]
                            if part.provider.is_none()
                                && matches!(
                                    part.body.output(),
                                    Some(ItemBody::Summary {
                                        progress: ItemSummary::Failed { .. }
                                            | ItemSummary::Cancelled { .. }
                                    })
                                ) =>
                        {
                            None
                        }
                        _ => return Err(AppError::Conflict),
                    };
                    summary = Some(progress);
                    let _ = request.reply.send(Ok(parts));
                }
                _ => return Err(AppError::Conflict),
            }
        }
        Ok(summary.flatten())
    };
    let (report, collected) = tokio::join!(run, collect);
    let collected = collected?;
    let completion = match (report.outcome.result, collected) {
        (TurnResult::Stopped(StopReason::EndTurn), Some(text)) => {
            CompactionCompletion::Finished(text)
        }
        (TurnResult::Cancelled, _) => CompactionCompletion::Cancelled,
        _ => CompactionCompletion::Failed,
    };
    let control = store.control.clone();
    store
        .with_session(scope, move |c, owner| {
            let flags = control.read();
            let completion =
                if cancellation.is_cancelled() || flags.is_stopping_scope(scope.session_id, root) {
                    CompactionCompletion::Cancelled
                } else {
                    completion
                };
            owner.finish_compaction(c, execution, completion, report.outcome.usage)
        })
        .await
}

#[cfg(test)]
#[path = "auto_compaction_tests.rs"]
mod tests;
