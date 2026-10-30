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
                    match &part.body {
                        ash_core::PartBody::ContextBaseline { values } => {
                            result.reset_baseline(values.clone());
                            output.retain(|item: &Arc<ash_core::Item>| {
                                !matches!(
                                    item.as_ref(),
                                    ash_core::Item::Context(_) | ash_core::Item::Continuation(_)
                                )
                            });
                        }
                        ash_core::PartBody::Summary {
                            progress: ash_core::SummaryProgress::Finished { text, .. },
                        } => {
                            result = result.with_summary(text.clone());
                        }
                        _ => output.extend(
                            part.model_items(route, protocol, model)
                                .into_iter()
                                .map(Arc::new),
                        ),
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

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{
        Branch, BranchId, FileChange, FileChangeStatus, FileChanges, MessageId, MessageResult,
        QueueOrder, SessionId, Usage,
    };

    #[test]
    fn a_later_baseline_removes_old_updates_from_the_retained_exchange() {
        use ash_core::{ContextUpdate, InstructionFile, Item, Part, PartBody, SummaryProgress};
        let value = ContextUpdate::Instructions {
            files: vec![InstructionFile {
                path: "AGENTS.md".into(),
                body: "latest".into(),
            }],
        };
        let session_id = SessionId::new();
        let branch_id = BranchId::new();
        let mut branch = Branch::root(branch_id, session_id);
        let mut input = Message::input(
            MessageId::new(),
            session_id,
            branch_id,
            "retained".into(),
            QueueOrder(1),
            String::new(),
        );
        let mut assistant = branch
            .claim(&mut input, MessageId::new(), String::new())
            .unwrap();
        assistant
            .confirm(
                vec![
                    Part::new(PartBody::Context {
                        update: value.clone(),
                    }),
                    Part::text("answer"),
                ],
                Usage::default(),
            )
            .unwrap();
        assistant
            .finish(MessageResult::Yielded, "later".into(), Usage::default())
            .unwrap();
        let mut compaction = Message::compaction(MessageId::new(), &branch, String::new());
        compaction
            .confirm(
                vec![
                    Part::new(PartBody::Summary {
                        progress: SummaryProgress::Finished {
                            text: "summary".into(),
                            covered_through: MessageId::new(),
                            elapsed_seconds: 0,
                        },
                    }),
                    Part::new(PartBody::ContextBaseline {
                        values: vec![value.clone()],
                    }),
                ],
                Usage::default(),
            )
            .unwrap();
        let loaded = projection(&[input, assistant, compaction], None, "p/m", "openai", "m");
        let mut expected = ModelContext::default()
            .with_baseline(vec![value])
            .with_summary("summary".into());
        expected.push(
            "retained".into(),
            vec![Arc::new(Item::Text("answer".into()))],
        );
        assert_eq!(loaded, expected);
    }

    #[test]
    fn file_changes_do_not_enter_model_context() {
        let session_id = SessionId::new();
        let branch_id = BranchId::new();
        let mut input = Message::input(
            MessageId::new(),
            session_id,
            branch_id,
            Input::user("question"),
            QueueOrder(1),
            String::new(),
        );
        let mut branch = Branch::root(branch_id, session_id);
        let mut assistant = branch
            .claim(&mut input, MessageId::new(), String::new())
            .unwrap();
        assistant
            .finish(MessageResult::Yielded, "later".into(), Usage::default())
            .unwrap();
        assistant.changes = FileChanges::summarize(
            vec![FileChange {
                path: "secret-change.txt".into(),
                previous_path: None,
                status: FileChangeStatus::Added,
                stats: ash_core::FileChangeStats::Lines {
                    added: 17,
                    deleted: 3,
                },
            }],
            500,
        );
        let context = projection(&[input, assistant], None, "p/m", "openai", "m");
        let rendered = format!("{context:?}");
        assert!(!rendered.contains("secret-change.txt"));
        assert!(!rendered.contains("+17"));
    }
}
