use crate::storage::Store;
use ash_agent::engine::{Compaction, Context};
use ash_core::{
    AshError, Content, Delivery, Input, Message, MessageId, MessageState, ModelContext, Role,
};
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
    let keep = if current.is_some() {
        inputs.len().saturating_sub(2)
    } else {
        inputs.len().saturating_sub(1)
    };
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
        .find(|m| m.execution().is_some())
        .map(|m| Compaction {
            covered_through: m.id,
            prefix: prefix(),
        });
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
                    next.content.insert(
                        0,
                        Content::Text(format!(
                            "<agent_message session_id=\"{}\" message_id=\"{}\">",
                            source.session_id, source.message_id
                        )),
                    );
                    next.content.push(Content::Text("</agent_message>".into()));
                }
                input = Some(next);
                owner = match delivery {
                    Delivery::Claimed { by } => Some(*by),
                    _ => None,
                };
            }
            MessageState::Assistant { .. } | MessageState::Compaction { .. } => {
                for part in &message.parts {
                    if let ash_core::PartBody::Summary { text, .. } = &part.body {
                        result = result.with_summary(text.clone());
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
