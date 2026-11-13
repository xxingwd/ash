use crate::storage::Store;
use ash_agent::{
    compaction::{history_prefix_len, CompactionPlan},
    engine::ExecutionContext,
};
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
    input_budget: usize,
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
    let model_id = ash_core::ModelId::new(model);
    let count = history_prefix_len(&model_context, input_budget, |context| {
        Ok(ash_core::estimate_request_tokens(
            ash_core::ModelRequestRef {
                model: &model_id,
                session_id: None,
                system: None,
                context,
                tools: &[],
                max_tokens: None,
            },
        ))
    })?;
    // In-execution summaries can remove older exchanges from the projection.
    // Match the surviving model exchanges to the trailing input messages.
    let offset = exchanges.len().saturating_sub(
        model_context.history().len() + usize::from(model_context.current().is_some()),
    );
    let split = if count == 0 {
        0
    } else {
        exchanges
            .get(offset + count)
            .copied()
            .unwrap_or(messages.len())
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
                        ash_core::PartBody::ResponseEnd { budget } => {
                            result.set_budget_checkpoint(budget.clone());
                            output.extend(
                                part.model_items(route, protocol, model)
                                    .into_iter()
                                    .map(|item| (position, Arc::new(item))),
                            );
                        }
                        ash_core::PartBody::ContextBaseline { values, system } => {
                            result.reset_baseline(values.clone(), system.clone());
                            output.retain(|(_, item): &(usize, Arc<ash_core::Item>)| {
                                !matches!(
                                    item.as_ref(),
                                    ash_core::Item::Context(_)
                                        | ash_core::Item::Continuation(_)
                                        | ash_core::Item::ContinuationReset
                                )
                            });
                        }
                        ash_core::PartBody::ContinuationReset => {
                            result.invalidate_continuations();
                            output.retain(|(_, item): &(usize, Arc<ash_core::Item>)| {
                                !matches!(item.as_ref(), ash_core::Item::Continuation(_))
                            });
                            output.push((position, Arc::new(ash_core::Item::ContinuationReset)));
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
                                let system = ash_core::render_system(&baseline);
                                result = ModelContext::default().with_baseline(baseline, system);
                                input = Some(ModelContext::continuation_input());
                                let covered = positions[covered_part];
                                output.retain(|(position, item)| {
                                    *position > covered
                                        && !matches!(
                                            item.as_ref(),
                                            ash_core::Item::Context(_)
                                                | ash_core::Item::Continuation(_)
                                                | ash_core::Item::ContinuationReset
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
    use ash_core::{Branch, BranchId, MessageId, MessageResult, QueueOrder, SessionId, Usage};

    fn checkpoint() -> ash_core::BudgetCheckpoint {
        ash_core::BudgetCheckpoint {
            version: ash_core::REQUEST_ESTIMATE_VERSION,
            scope: ash_core::RequestScope {
                identity: "request identity".into(),
                prefix_len: 1,
                prefix_hash: "measured prefix".into(),
            },
            estimated_input: 100,
            observed_input: 150,
        }
    }

    #[test]
    fn checkpoints_restore_only_at_response_boundaries_and_obey_later_invalidations() {
        use ash_core::{Part, PartBody, SummaryProgress};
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
        let execution = branch
            .claim(&mut input, MessageId::new(), String::new())
            .unwrap();
        let response = Part::new(PartBody::ResponseEnd {
            budget: Some(checkpoint()),
        });
        let project = |execution: &Message| {
            projection(
                &[input.clone(), execution.clone()],
                Some(execution.id),
                "p/m",
                "openai",
                "m",
            )
        };
        for invalidation in [
            Part::new(PartBody::ContextBaseline {
                values: vec![],
                system: String::new(),
            }),
            Part::new(PartBody::ContinuationReset),
            Part::new(PartBody::Summary {
                progress: SummaryProgress::Finished {
                    text: "summary".into(),
                    covered_through: execution.id,
                    covered_part: None,
                    elapsed_seconds: 0,
                },
            }),
            Part::new(PartBody::Summary {
                progress: SummaryProgress::Finished {
                    text: "execution summary".into(),
                    covered_through: execution.id,
                    covered_part: Some(response.id),
                    elapsed_seconds: 0,
                },
            }),
            Part::new(PartBody::ResponseEnd { budget: None }),
        ] {
            let mut execution = execution.clone();
            execution
                .confirm(vec![response.clone()], Usage::default())
                .unwrap();
            assert_eq!(project(&execution).budget_checkpoint(), Some(&checkpoint()));
            execution
                .confirm(vec![invalidation], Usage::default())
                .unwrap();
            assert!(project(&execution).budget_checkpoint().is_none());
            execution
                .confirm(
                    vec![Part::new(PartBody::ResponseEnd {
                        budget: Some(checkpoint()),
                    })],
                    Usage::default(),
                )
                .unwrap();
            assert_eq!(project(&execution).budget_checkpoint(), Some(&checkpoint()));
        }
    }

    #[test]
    fn an_edited_prefix_cannot_reuse_a_preserved_response_checkpoint() {
        use ash_core::{
            BudgetCheckpoint, ModelId, ModelRequest, Part, PartBody, RequestEstimate, RequestScope,
            REQUEST_ESTIMATE_VERSION,
        };
        let session = SessionId::new();
        let branch_id = BranchId::new();
        let mut branch = Branch::root(branch_id, session);
        let mut input = Message::input(
            MessageId::new(),
            session,
            branch_id,
            "original".into(),
            QueueOrder(1),
            String::new(),
        );
        let mut execution = branch
            .claim(&mut input, MessageId::new(), String::new())
            .unwrap();
        let request = |input: &Message, execution: &Message| ModelRequest {
            model: ModelId::new("m"),
            session_id: None,
            system: None,
            context: projection(
                &[input.clone(), execution.clone()],
                Some(execution.id),
                "p/m",
                "openai",
                "m",
            ),
            tools: vec![],
            max_tokens: None,
        };
        let checkpoint = BudgetCheckpoint {
            scope: RequestScope::capture(request(&input, &execution).view(), "p/m", None),
            ..checkpoint()
        };
        execution
            .confirm(
                vec![Part::new(PartBody::ResponseEnd {
                    budget: Some(checkpoint.clone()),
                })],
                Usage::default(),
            )
            .unwrap();
        input.parts = vec![Part::text("edited")];
        let edited = request(&input, &execution);
        assert_eq!(edited.context.budget_checkpoint(), Some(&checkpoint));
        assert_eq!(
            checkpoint.calibrated_tokens(
                edited.view(),
                "p/m",
                None,
                RequestEstimate {
                    input_tokens: 100,
                    output_reserve: None,
                    payload_bytes: None,
                    version: REQUEST_ESTIMATE_VERSION,
                },
            ),
            None
        );
    }

    #[test]
    fn summary_cursors_preserve_tails_even_when_the_covered_part_has_no_model_items() {
        use ash_core::{Part, PartBody, SummaryProgress};
        for covered in [
            Part::text("covered"),
            Part::new(PartBody::ContextBaseline {
                values: vec![],
                system: String::new(),
            }),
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
    fn continuation_resets_clear_history_and_current_data_but_preserve_boundaries() {
        use ash_core::{Item, Part, PartBody, ProviderData};
        let session = SessionId::new();
        let branch_id = BranchId::new();
        let mut branch = Branch::root(branch_id, session);
        let continuation = |text: &str| {
            let mut part = Part::text(text);
            part.provider = Some(ProviderData {
                tools_hash: None,
                route: "p/m".into(),
                protocol: "openai".into(),
                model: "m".into(),
                data: serde_json::json!({"id": text}),
            });
            part
        };
        let mut first_input = Message::input(
            MessageId::new(),
            session,
            branch_id,
            "first".into(),
            QueueOrder(1),
            String::new(),
        );
        let mut first = branch
            .claim(&mut first_input, MessageId::new(), String::new())
            .unwrap();
        first
            .confirm(
                vec![
                    continuation("old history"),
                    Part::new(PartBody::ResponseEnd { budget: None }),
                ],
                Usage::default(),
            )
            .unwrap();
        first
            .finish(MessageResult::Yielded, "later".into(), Usage::default())
            .unwrap();
        let mut next_input = Message::input(
            MessageId::new(),
            session,
            branch_id,
            "next".into(),
            QueueOrder(2),
            String::new(),
        );
        let mut next = branch
            .claim(&mut next_input, MessageId::new(), String::new())
            .unwrap();
        next.confirm(
            vec![
                continuation("old current"),
                Part::new(PartBody::ContinuationReset),
                continuation("new current"),
                Part::new(PartBody::ResponseEnd { budget: None }),
            ],
            Usage::default(),
        )
        .unwrap();
        let context = projection(
            &[first_input, first, next_input, next.clone()],
            Some(next.id),
            "p/m",
            "openai",
            "m",
        );
        assert!(!context.history()[0]
            .1
            .iter()
            .any(|item| matches!(item.as_ref(), Item::Continuation(_))));
        assert!(matches!(
            context.history()[0].1.last().unwrap().as_ref(),
            Item::ResponseEnd
        ));
        let items = context.current().unwrap().1;
        assert!(matches!(items[1].as_ref(), Item::ContinuationReset));
        let continuations: Vec<_> = items
            .iter()
            .filter_map(|item| match item.as_ref() {
                Item::Continuation(data) => Some(data.data.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            continuations,
            vec![serde_json::json!({"id": "new current"})]
        );
        assert!(matches!(items.last().unwrap().as_ref(), Item::ResponseEnd));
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
                        update: value.clone().into(),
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
                        values: vec![value.clone().into()],
                        system: "frozen baseline".into(),
                    }),
                ],
                Usage::default(),
            )
            .unwrap();
        let loaded = projection(&[input, assistant, compaction], None, "p/m", "openai", "m");
        let mut expected = ModelContext::default()
            .with_baseline(vec![value.into()], "frozen baseline".into())
            .with_summary("summary".into());
        expected.push(
            "retained".into(),
            vec![Arc::new(Item::Text("answer".into()))],
        );
        assert_eq!(loaded, expected);
    }
}
