use crate::storage::Store;
use ash_agent::engine::{CompactionPlan, ExecutionContext};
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
) -> Result<ExecutionContext, AshError> {
    let messages = store.context(branch).await?;
    let ids = messages
        .iter()
        .flat_map(|message| &message.parts)
        .flat_map(|part| match &part.body {
            ash_core::PartBody::Received { input_ids } => input_ids.as_slice(),
            _ => &[],
        })
        .copied()
        .collect();
    // Resolve each canonical input once; receipts preserve their own ordering.
    let inputs = store
        .input_messages(ids)
        .await?
        .into_iter()
        .map(|message| {
            (
                message.id,
                Arc::new(ash_core::Item::Input(Arc::new(message.model_input()))),
            )
        })
        .collect();
    let projection =
        |slice: &[Message]| projection_resolved(slice, current, route, protocol, model, &inputs);
    let model_context = projection(&messages);
    let exchanges = messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| (m.role() == Role::User).then_some(i))
        .collect::<Vec<_>>();
    // Keep only the newest exchange outside the compaction prefix. While an
    // assistant is running, this is the current exchange; a previous completed
    // exchange may itself be large enough that it must be summarized too.
    let keep = exchanges.len().saturating_sub(1);
    let split = if exchanges.len() <= 1 && current.is_none() {
        messages.len()
    } else {
        exchanges.get(keep).copied().unwrap_or(0)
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
        .map(|m| CompactionPlan {
            covered_part: None,
            covered_through: m.id,
            prefix: prefix(),
        })
        .filter(|plan| !plan.prefix.history().is_empty());
    Ok(ExecutionContext {
        model: model_context,
        compaction,
    })
}
fn projection_resolved(
    messages: &[Message],
    current: Option<MessageId>,
    route: &str,
    protocol: &str,
    model: &str,
    inputs: &std::collections::HashMap<MessageId, Arc<ash_core::Item>>,
) -> ModelContext {
    let mut result = ModelContext::default();
    let mut input: Option<Input> = None;
    let mut output = Vec::new();
    // Keep Part positions through projection: one Part may produce several model
    // items, while receipts and baselines can produce none.
    let mut positions = std::collections::HashMap::new();
    let mut owner = None;
    for message in messages {
        match &message.state {
            MessageState::Input { delivery, .. } => {
                if let Some(previous) = input.take() {
                    result.push(previous, output.drain(..).map(|(_, item)| item).collect());
                }
                input = Some(message.model_input());
                owner = match delivery {
                    Delivery::Claimed { by } => Some(*by),
                    _ => None,
                };
            }
            MessageState::Assistant { .. } | MessageState::Compaction { .. } => {
                for part in &message.parts {
                    let position = positions.len();
                    positions.insert(part.id, position);
                    match &part.body {
                        ash_core::PartBody::Received { input_ids } => {
                            output.extend(input_ids.iter().map(|id| (position, inputs[id].clone())))
                        }
                        ash_core::PartBody::ContextBaseline { values } => {
                            result.reset_baseline(values.clone());
                            output.retain(|(_, item): &(usize, Arc<ash_core::Item>)| {
                                !matches!(
                                    item.as_ref(),
                                    ash_core::Item::Context(_) | ash_core::Item::Continuation(_)
                                )
                            });
                        }
                        ash_core::PartBody::Summary {
                            progress:
                                ash_core::SummaryProgress::Finished {
                                    text, covered_part, ..
                                },
                        } => {
                            if let Some(covered_part) = covered_part {
                                let baseline = result
                                    .clone()
                                    .with_current(
                                        input.clone().unwrap_or_default(),
                                        output.iter().map(|(_, item)| item.clone()).collect(),
                                    )
                                    .effective_context()
                                    .into_updates();
                                result = ModelContext::default().with_baseline(baseline);
                                input = Some(ModelContext::continuation_input());
                                let covered = positions[covered_part];
                                output.retain(|(position, item)| {
                                    *position > covered
                                        && !matches!(
                                            item.as_ref(),
                                            ash_core::Item::Context(_)
                                                | ash_core::Item::Continuation(_)
                                        )
                                });
                            }
                            result = result.with_summary(text.clone());
                        }
                        _ => output.extend(
                            part.model_items(route, protocol, model)
                                .into_iter()
                                .map(|item| (position, Arc::new(item))),
                        ),
                    }
                }
            }
        }
    }
    if let Some(input) = input {
        let output = output.into_iter().map(|(_, item)| item).collect();
        if current.is_some() && owner == current {
            result = result.with_current(input, output);
        } else {
            result.push(input, output);
        }
    }
    result
}

#[cfg(test)]
fn projection(
    messages: &[Message],
    current: Option<MessageId>,
    route: &str,
    protocol: &str,
    model: &str,
) -> ModelContext {
    projection_resolved(
        messages,
        current,
        route,
        protocol,
        model,
        &Default::default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{
        Branch, BranchId, FileChange, FileChangeStatus, FileChanges, MessageId, MessageResult,
        QueueOrder, SessionId, Usage,
    };

    #[test]
    fn summary_cursors_preserve_tails_even_when_the_covered_part_has_no_model_items() {
        use ash_core::{Part, PartBody, SummaryProgress};
        for covered in [
            Part::text("covered"),
            Part::new(PartBody::ContextBaseline { values: vec![] }),
        ] {
            let session = SessionId::new();
            let branch_id = BranchId::new();
            let mut branch = Branch::root(branch_id, session);
            let mut input = Message::input(
                MessageId::new(),
                session,
                branch_id,
                "task".into(),
                QueueOrder(1),
                String::new(),
            );
            let mut execution = branch
                .claim(&mut input, MessageId::new(), String::new())
                .unwrap();
            execution
                .confirm(vec![covered.clone()], Usage::default())
                .unwrap();
            let project = |execution: &Message| {
                projection(
                    &[input.clone(), execution.clone()],
                    Some(execution.id),
                    "p/m",
                    "openai",
                    "m",
                )
            };
            let count = project(&execution).current().unwrap().1.len();
            execution
                .confirm(vec![Part::text("uncovered")], Usage::default())
                .unwrap();
            let mut expected = project(&execution);
            expected
                .compact_execution(count, "first summary".into())
                .unwrap();
            let execution_id = execution.id;
            let summary = |covered, text: &str| {
                Part::new(PartBody::Summary {
                    progress: SummaryProgress::Finished {
                        covered_through: execution_id,
                        covered_part: Some(covered),
                        text: text.into(),
                        elapsed_seconds: 0,
                    },
                })
            };
            let first = summary(covered.id, "first summary");
            execution
                .confirm(vec![first.clone()], Usage::default())
                .unwrap();
            assert_eq!(project(&execution), expected);
            let count = expected.current().unwrap().1.len();
            execution
                .confirm(vec![Part::text("second uncovered")], Usage::default())
                .unwrap();
            expected
                .append_current([Arc::new(ash_core::Item::Text("second uncovered".into()))])
                .unwrap();
            expected
                .compact_execution(count, "second summary".into())
                .unwrap();
            execution
                .confirm(vec![summary(first.id, "second summary")], Usage::default())
                .unwrap();
            assert_eq!(project(&execution), expected);
        }
    }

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
                            covered_part: None,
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
