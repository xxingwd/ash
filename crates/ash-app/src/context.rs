use crate::storage::Store;
use ash_agent::engine::{Compaction, Context};
use ash_core::{AshError, Delivery, Input, Message, MessageId, MessageState, ModelContext, Role};
use std::sync::Arc;

/// Only the selected parent path contributes to a request. Queued input is separate.
pub(crate) async fn load(
    store: &Store,
    branch: ash_core::BranchId,
    current: Option<MessageId>,
    route: &str,
    protocol: &str,
    model: &str,
) -> Result<Context, AshError> {
    let messages = store.context(branch).await?;
    let projection = |slice: &[Message]| projection(slice, current, route, protocol, model);
    let model_context = projection(&messages);
    let inputs = messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| (m.role() == Role::User).then_some(i))
        .collect::<Vec<_>>();
    // Keep only the newest exchange outside the compaction prefix. While an
    // assistant is running, this is the current exchange; a previous completed
    // exchange may itself be large enough that it must be summarized too.
    let keep = inputs.len().saturating_sub(1);
    let split = if inputs.len() <= 1 && current.is_none() {
        messages.len()
    } else {
        inputs.get(keep).copied().unwrap_or(0)
    };
    let prefix = || {
        let prefix = projection(&messages[..split]).without_current();
        match model_context.summary() {
            Some(summary) => prefix.with_summary(summary.into()),
            None => prefix,
        }
    };
    let compaction = messages[..split]
        .iter()
        .rev()
        .find(|m| {
            m.execution()
                .is_some_and(|execution| !execution.is_running())
        })
        .map(|m| Compaction {
            covered_through: m.id,
            prefix: prefix(),
        })
        .filter(|plan| !plan.prefix.history().is_empty());
    Ok(Context {
        model: model_context,
        compaction,
    })
}
fn projection(
    messages: &[Message],
    current: Option<MessageId>,
    route: &str,
    protocol: &str,
    model: &str,
) -> ModelContext {
    let mut result = ModelContext::default();
    let mut input: Option<Input> = None;
    let mut output = Vec::new();
    let mut owner = None;
    for message in messages {
        match &message.state {
            MessageState::User { delivery, .. } => {
                if let Some(previous) = input.take() {
                    result.push(previous, std::mem::take(&mut output));
                }
                let mut next = message.input_content();
                if let Some(source) = &message.source {
                    next.content = ash_core::wrap_agent_message(
                        next.content,
                        source.session_id,
                        source.message_id,
                    );
                }
                input = Some(next);
                owner = match delivery {
                    Delivery::Claimed { by } => Some(*by),
                    _ => None,
                };
            }
            MessageState::Assistant { .. } | MessageState::Compaction { .. } => {
                for part in &message.parts {
                    if let Some((text, _)) = part.summary() {
                        result = result.with_summary(text.into());
                    } else {
                        output.extend(
                            part.model_items(route, protocol, model)
                                .into_iter()
                                .map(Arc::new),
                        );
                    }
                }
            }
        }
    }
    if let Some(input) = input {
        if current.is_some() && owner == current {
            result = result.with_current(input, output);
        } else {
            result.push(input, output);
        }
    }
    result
}
