//! Model requests projected from the selected, bounded Turn/Item history only.
use crate::turn_parts;
use ash_agent::{
    compaction::{history_prefix_len, CompactionPlan},
    engine::ExecutionContext,
};
use ash_core::{
    AppError, AshError, BudgetCheckpoint, ContextRecord, Input, Item, ItemBody, ItemId,
    ItemSummary, MessageContent, MessageSource, ModelContext, ModelId, ModelItem, ModelRequestRef,
    ToolCall, ToolProgress, Turn, TurnCursor, TurnId, TurnKind, TurnState,
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

type Result<T> = std::result::Result<T, AshError>;
struct Exchange {
    owner: TurnId,
    turn_index: usize,
    input: Input,
    continuation: bool,
    output: Vec<(usize, Arc<ModelItem>)>,
}
#[derive(Default)]
struct Projection {
    exchanges: Vec<Exchange>,
    baseline: Option<(Vec<ContextRecord>, String)>,
    summary: Option<String>,
    budget: Option<BudgetCheckpoint>,
}
impl Projection {
    fn base_context(&self) -> ModelContext {
        let mut context = ModelContext::default();
        if let Some((values, system)) = &self.baseline {
            context = context.with_baseline(values.clone(), system.clone());
        }
        if let Some(summary) = &self.summary {
            context = context.with_summary(summary.clone());
        }
        context
    }

    fn context(&self, current: Option<TurnId>) -> ModelContext {
        let mut context = self.base_context();
        for exchange in &self.exchanges {
            let output = exchange
                .output
                .iter()
                .map(|(_, item)| item.clone())
                .collect();
            if current == Some(exchange.owner) {
                context = context.with_current(exchange.input.clone(), output);
            } else {
                context.push(exchange.input.clone(), output);
            }
        }
        context.set_budget_checkpoint(self.budget.clone());
        context
    }
    fn clear_context_items(&mut self) {
        for exchange in &mut self.exchanges {
            exchange.output.retain(|(_, item)| {
                !matches!(
                    item.as_ref(),
                    ModelItem::Context(_)
                        | ModelItem::Continuation(_)
                        | ModelItem::ContinuationReset
                )
            });
        }
        self.budget = None;
    }
    fn append(
        &mut self,
        position: usize,
        items: impl IntoIterator<Item = ModelItem>,
    ) -> Result<()> {
        let items: Vec<_> = items.into_iter().map(Arc::new).collect();
        if items.is_empty() {
            return Ok(());
        }
        self.exchanges
            .last_mut()
            .ok_or(AppError::Conflict)?
            .output
            .extend(items.into_iter().map(|item| (position, item)));
        Ok(())
    }
    fn summarize(
        &mut self,
        cursor: TurnCursor,
        text: &str,
        turns: &HashMap<TurnId, usize>,
        positions: &HashMap<ItemId, (TurnId, usize)>,
    ) -> Result<()> {
        let (covered_turn, through) = match cursor {
            TurnCursor::EndOfTurn { turn_id } => (turn_id, None),
            TurnCursor::ThroughItem { turn_id, item_id } => {
                let (owner, position) = positions.get(&item_id).ok_or(AppError::Conflict)?;
                if *owner != turn_id {
                    return Err(AppError::Conflict.into());
                }
                (turn_id, Some(*position))
            }
        };
        let covered_index = *turns.get(&covered_turn).ok_or(AppError::Conflict)?;
        let effective = self.context(None).effective_context().into_updates();
        self.exchanges.retain_mut(|exchange| {
            let index = exchange.turn_index;
            if index < covered_index {
                return false;
            }
            if index == covered_index {
                let Some(through) = through else {
                    return false;
                };
                exchange.input = ModelContext::continuation_input();
                exchange.continuation = true;
                exchange.output.retain(|(position, _)| *position > through);
            }
            true
        });
        let system = ash_core::render_system(&effective);
        self.baseline = Some((effective, system));
        self.summary = Some(text.into());
        self.clear_context_items();
        Ok(())
    }
}

/// SQL supplies the selected parent path and applies provider-floor invalidation.
/// Every Vec is already bounded by its branch cursor. No queued input is loaded.
pub(crate) fn project(
    path: &[(Turn, Vec<Item>)],
    current: Option<TurnId>,
    route: &str,
    protocol: &str,
    model: &str,
    input_budget: usize,
) -> Result<ExecutionContext> {
    if current.is_some_and(|id| path.last().is_none_or(|(turn, _)| turn.id != id)) {
        return Err(AppError::Conflict.into());
    }
    let mut projection = Projection::default();
    let mut turns = HashMap::new();
    let mut positions = HashMap::new();
    let mut endpoints = HashMap::new();
    let finished: HashSet<_> = path
        .iter()
        .filter_map(|(turn, _)| matches!(turn.state, TurnState::Finished { .. }).then_some(turn.id))
        .collect();
    let session = path.first().map(|(turn, _)| turn.session_id);
    for (turn_index, (turn, items)) in path.iter().enumerate() {
        if Some(turn.session_id) != session || turns.insert(turn.id, turn_index).is_some() {
            return Err(AppError::Conflict.into());
        }
        let (kind, parent) = match &turn.state {
            TurnState::Running {
                execution, parent, ..
            } => (*execution, *parent),
            TurnState::Finished {
                execution, parent, ..
            } => (*execution, *parent),
            TurnState::Pending { .. } | TurnState::Withdrawn { .. } => {
                return Err(AppError::Conflict.into())
            }
        };
        if let Some((previous, previous_items)) =
            turn_index.checked_sub(1).map(|index| &path[index])
        {
            let valid = match parent {
                Some(TurnCursor::EndOfTurn { turn_id }) => {
                    turn_id == previous.id && matches!(previous.state, TurnState::Finished { .. })
                }
                Some(TurnCursor::ThroughItem { turn_id, item_id }) => {
                    turn_id == previous.id
                        && previous_items.last().is_some_and(|item| item.id == item_id)
                }
                None => false,
            };
            if !valid {
                return Err(AppError::Conflict.into());
            }
        }
        if kind == TurnKind::Conversation {
            let first = items.first().ok_or(AppError::Conflict)?;
            let ItemBody::Message {
                source,
                content,
                submission: Some(_),
                ..
            } = &first.body
            else {
                return Err(AppError::Conflict.into());
            };
            if first.position != 0 || matches!(source, MessageSource::Assistant) {
                return Err(AppError::Conflict.into());
            }
            projection.exchanges.push(Exchange {
                owner: turn.id,
                turn_index,
                input: turn_parts::input(first.id, source, content)?,
                continuation: false,
                output: vec![],
            });
        }
        let mut previous = None;
        for item in items {
            if item.turn_id != turn.id
                || item.session_id != turn.session_id
                || previous.is_some_and(|position| position >= item.position)
                || positions.contains_key(&item.id)
            {
                return Err(AppError::Conflict.into());
            }
            previous = Some(item.position);
            let position = positions.len();
            // A Summary must only use positions already seen, not itself or future data.
            match &item.body {
                ItemBody::Summary {
                    progress: ItemSummary::Finished { text, covered, .. },
                } => {
                    let covered_turn = match covered {
                        TurnCursor::EndOfTurn { turn_id }
                        | TurnCursor::ThroughItem { turn_id, .. } => *turn_id,
                    };
                    let covered_index = *turns.get(&covered_turn).ok_or(AppError::Conflict)?;
                    let end_is_loaded = path.get(covered_index + 1).is_some_and(|(next, _)| {
                        matches!(&next.state,
                            TurnState::Running { parent: Some(TurnCursor::EndOfTurn { turn_id }), .. }
                            | TurnState::Finished { parent: Some(TurnCursor::EndOfTurn { turn_id }), .. }
                            if *turn_id == covered_turn)
                    });
                    if covered_index > turn_index
                        || (matches!(covered, TurnCursor::EndOfTurn { .. })
                            && (covered_index == turn_index || !end_is_loaded))
                    {
                        return Err(AppError::Conflict.into());
                    }
                    projection.summarize(*covered, text, &turns, &positions)?;
                }
                ItemBody::ContextBaseline { values, system } => {
                    projection.clear_context_items();
                    projection.baseline = Some((values.clone(), system.clone()));
                }
                ItemBody::ContinuationReset => {
                    projection.budget = None;
                    for exchange in &mut projection.exchanges {
                        exchange.output.retain(|(_, item)| {
                            !matches!(item.as_ref(), ModelItem::Continuation(_))
                        });
                    }
                    projection.append(position, [ModelItem::ContinuationReset])?;
                }
                ItemBody::ResponseEnd { budget } => {
                    projection.budget = budget.clone();
                    projection.append(position, [ModelItem::ResponseEnd])?;
                }
                ItemBody::Message {
                    source, content, ..
                } if !matches!(source, MessageSource::Assistant) => {
                    if !(kind == TurnKind::Conversation && item.position == 0) {
                        projection.append(
                            position,
                            [ModelItem::Input(Arc::new(turn_parts::input(
                                item.id, source, content,
                            )?))],
                        )?;
                    }
                }
                body => projection.append(position, model_items(body))?,
            }
            if !matches!(
                &item.body,
                ItemBody::ContextBaseline { .. }
                    | ItemBody::Summary {
                        progress: ItemSummary::Finished { .. }
                    }
            ) {
                if let Some(data) = item.provider.as_ref().filter(|data| {
                    data.route == route && data.protocol == protocol && data.model == model
                }) {
                    projection.append(
                        position,
                        [ModelItem::Continuation(ash_core::Continuation {
                            tools_hash: data.tools_hash.clone(),
                            protocol: data.protocol.clone(),
                            model: data.model.clone(),
                            data: data.data.clone(),
                        })],
                    )?;
                }
            }
            positions.insert(item.id, (turn.id, position));
            endpoints.insert(turn.id, item.id);
        }
    }
    // Keep a covered exchange while traversing: later Items of its owner may
    // still append an uncovered tail. Only the final empty, finished continuation
    // is redundant; removing it earlier would lose that ownership.
    projection.exchanges.retain(|exchange| {
        !exchange.continuation
            || !exchange.output.is_empty()
            || !finished.contains(&exchange.owner)
            || current == Some(exchange.owner)
    });
    let context = projection.context(current);
    let model_id = ModelId::new(model);
    let count = history_prefix_len(&context, input_budget, |context| {
        Ok(ash_core::estimate_request_tokens(ModelRequestRef {
            model: &model_id,
            session_id: None,
            system: None,
            context,
            tools: &[],
            max_tokens: None,
        }))
    })?;
    let compaction = if count == 0 {
        None
    } else {
        let exchange = projection
            .exchanges
            .iter()
            .filter(|exchange| Some(exchange.owner) != current)
            .nth(count - 1)
            .ok_or(AppError::Conflict)?;
        let endpoint = *endpoints.get(&exchange.owner).ok_or(AppError::Conflict)?;
        let mut prefix = projection.base_context();
        for (input, output) in context.history().iter().take(count) {
            prefix.push(input.as_ref().clone(), output.clone());
        }
        Some(CompactionPlan {
            covered: TurnCursor::ThroughItem {
                turn_id: exchange.owner,
                item_id: endpoint,
            },
            prefix,
            execution: false,
        })
    };
    Ok(ExecutionContext {
        model: context,
        compaction,
    })
}

fn model_items(body: &ItemBody) -> Vec<ModelItem> {
    match body {
        ItemBody::Message { content, .. } => content
            .iter()
            .filter_map(|content| match content {
                MessageContent::Text { text } => Some(ModelItem::Text(text.clone())),
                MessageContent::Image { .. } => None,
            })
            .collect(),
        ItemBody::Reasoning {
            text,
            elapsed_seconds,
        } if !text.is_empty() => vec![ModelItem::Thought {
            text: text.clone(),
            elapsed_seconds: *elapsed_seconds,
        }],
        ItemBody::Tool {
            call_id,
            name,
            progress: ToolProgress::Finished { input, result },
            ..
        } => vec![ModelItem::ToolCall(ToolCall {
            id: call_id.clone(),
            name: name.clone(),
            arguments: input.clone(),
            result: result.clone(),
        })],
        ItemBody::Context { update } => vec![ModelItem::Context(update.clone())],
        ItemBody::Reasoning { .. }
        | ItemBody::Tool { .. }
        | ItemBody::Summary { .. }
        | ItemBody::ContextBaseline { .. }
        | ItemBody::ResponseEnd { .. }
        | ItemBody::ContinuationReset => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{
        BranchId, Content, ContextUpdate, InputMode, MessageContent, QueueOrder, SessionId,
        Submission, TurnResult, Usage,
    };
    fn turn(session: SessionId, parent: Option<TurnCursor>) -> Turn {
        Turn {
            id: TurnId::new(),
            session_id: session,
            branch_id: BranchId::new(),
            created_at: "2026-11-17T00:00:00Z".into(),
            state: TurnState::Running {
                execution: TurnKind::Conversation,
                parent,
                started_at: "2026-11-17T00:00:00Z".into(),
                usage: Usage::default(),
                consumed_through: None,
            },
        }
    }
    fn item(turn: &Turn, position: u64, body: ItemBody) -> Item {
        Item {
            id: ItemId::new(),
            session_id: turn.session_id,
            turn_id: turn.id,
            position,
            body,
            provider: None,
        }
    }
    fn incoming(turn: &Turn, position: u64, source: MessageSource, text: &str) -> Item {
        item(
            turn,
            position,
            ItemBody::Message {
                source,
                content: vec![MessageContent::Text { text: text.into() }],
                submission: Some(Submission {
                    original_branch_id: turn.branch_id,
                    original_mode: InputMode::Followup,
                    queue_order: QueueOrder(position + 1),
                    created_at: "2026-11-17T00:00:00Z".into(),
                }),
                reply_to: None,
            },
        )
    }
    fn text(turn: &Turn, position: u64, text: &str) -> Item {
        item(
            turn,
            position,
            ItemBody::Message {
                source: MessageSource::Assistant,
                content: vec![MessageContent::Text { text: text.into() }],
                submission: None,
                reply_to: None,
            },
        )
    }
    fn record(text: &str) -> ContextRecord {
        ContextRecord {
            update: ContextUpdate::Section {
                source: "fixture".into(),
                key: "rules".into(),
                text: Some(text.into()),
            },
            text: text.into(),
            model_text: format!("frozen {text}"),
        }
    }
    #[test]
    fn projects_canonical_inputs_once_in_receive_order_with_trusted_sources_and_image_order() {
        let turn = turn(SessionId::new(), None);
        let first = incoming(&turn, 0, MessageSource::User, "first");
        let earlier = incoming(&turn, 2, MessageSource::Goal { revision: 7 }, "goal input");
        let mut later = incoming(
            &turn,
            3,
            MessageSource::Channel {
                channel_id: "channel".into(),
                sender: "sender".into(),
            },
            "channel input",
        );
        if let ItemBody::Message { content, .. } = &mut later.body {
            content.push(MessageContent::Image {
                media_type: "image/png".into(),
                data: vec![1, 2].into(),
                alt: Some("image".into()),
            });
        }
        let result = project(
            &[(
                turn.clone(),
                vec![
                    first,
                    text(&turn, 1, "before"),
                    earlier,
                    later,
                    text(&turn, 4, "answer"),
                ],
            )],
            Some(turn.id),
            "route",
            "openai",
            "model",
            8000,
        )
        .unwrap();
        assert!(result.model.history().is_empty());
        let (input, items) = result.model.current().unwrap();
        assert_eq!(input.text(), "first");
        assert!(matches!(items[0].as_ref(), ModelItem::Text(text) if text == "before"));
        assert!(
            matches!(items[1].as_ref(), ModelItem::Input(input) if input.text().contains("revision=\"7\"") && input.text().contains("goal input"))
        );
        let ModelItem::Input(input) = items[2].as_ref() else {
            panic!("channel input order changed");
        };
        assert!(
            matches!(input.content.as_slice(), [Content::Text(_), Content::Text(_), Content::Text(text), Content::Image { data, .. }, Content::Text(_), Content::Text(_)] if text == "channel input" && data.as_ref() == [1, 2])
        );
        assert!(matches!(items[3].as_ref(), ModelItem::Text(text) if text == "answer"));
    }
    #[test]
    fn frozen_baselines_resets_budget_and_provider_boundaries_survive_projection() {
        let turn = turn(SessionId::new(), None);
        let first = incoming(&turn, 0, MessageSource::User, "first");
        let old = item(
            &turn,
            1,
            ItemBody::Context {
                update: record("old"),
            },
        );
        let mut signed = text(&turn, 2, "signed");
        signed.provider = Some(ash_core::ProviderData {
            tools_hash: Some("tools".into()),
            route: "route".into(),
            protocol: "anthropic".into(),
            model: "model".into(),
            data: serde_json::json!({"signature":"private"}),
        });
        let baseline = item(
            &turn,
            3,
            ItemBody::ContextBaseline {
                values: vec![record("new")],
                system: "EXACT FROZEN SYSTEM".into(),
            },
        );
        let after = text(&turn, 4, "after");
        let mut signed_after = after.clone();
        signed_after.provider = signed.provider.clone();
        let path = vec![(
            turn.clone(),
            vec![first, old, signed, baseline, signed_after],
        )];
        let result = project(&path, Some(turn.id), "route", "anthropic", "model", 8000).unwrap();
        assert_eq!(result.model.system(), Some("EXACT FROZEN SYSTEM"));
        assert_eq!(result.model.context_updates(), vec![record("new")]);
        assert_eq!(
            result
                .model
                .current()
                .unwrap()
                .1
                .iter()
                .filter(|item| matches!(item.as_ref(), ModelItem::Continuation(_)))
                .count(),
            1
        );
        let mismatch = project(
            &path,
            Some(turn.id),
            "other-route",
            "anthropic",
            "model",
            8000,
        )
        .unwrap();
        assert!(!mismatch
            .model
            .current()
            .unwrap()
            .1
            .iter()
            .any(|item| matches!(item.as_ref(), ModelItem::Continuation(_))));
        let checkpoint = BudgetCheckpoint {
            version: 1,
            scope: ash_core::RequestScope {
                identity: "fixture".into(),
                prefix_len: 1,
                prefix_hash: "hash".into(),
            },
            estimated_input: 2,
            observed_input: 3,
        };
        let mut path = path;
        path[0].1.push(item(
            &turn,
            5,
            ItemBody::ResponseEnd {
                budget: Some(checkpoint.clone()),
            },
        ));
        assert_eq!(
            project(&path, Some(turn.id), "route", "anthropic", "model", 8000)
                .unwrap()
                .model
                .budget_checkpoint(),
            Some(&checkpoint)
        );
        path[0].1.push(item(&turn, 6, ItemBody::ContinuationReset));
        let reset = project(&path, Some(turn.id), "route", "anthropic", "model", 8000).unwrap();
        assert!(reset.model.budget_checkpoint().is_none());
        assert!(!reset
            .model
            .current()
            .unwrap()
            .1
            .iter()
            .any(|item| matches!(item.as_ref(), ModelItem::Continuation(_))));
    }
    #[test]
    fn compaction_quotes_respect_sources_completion_and_branch_cutoffs() {
        use ash_core::StopReason;

        let mut previous = turn(SessionId::new(), None);
        previous.state = TurnState::Finished {
            execution: TurnKind::Conversation,
            parent: None,
            started_at: previous.created_at.clone(),
            finished_at: previous.created_at.clone(),
            result: TurnResult::Stopped(StopReason::EndTurn),
            usage: Usage::default(),
            consumed_through: None,
        };
        let initial = incoming(&previous, 0, MessageSource::User, "最初的要求");
        let intermediate = text(&previous, 1, "intermediate progress");
        let boundary = item(&previous, 2, ItemBody::ResponseEnd { budget: None });
        let channel = incoming(
            &previous,
            3,
            MessageSource::Channel {
                channel_id: "review".into(),
                sender: "Alice".into(),
            },
            "Correction: keep \"this\" text",
        );
        let goal = incoming(
            &previous,
            4,
            MessageSource::Goal { revision: 1 },
            "not a user quote",
        );
        let end = item(&previous, 7, ItemBody::ResponseEnd { budget: None });
        let covered = TurnCursor::EndOfTurn {
            turn_id: previous.id,
        };
        let next = turn(previous.session_id, Some(covered));
        let future = incoming(&next, 0, MessageSource::User, "not covered");
        let truncated = TurnCursor::ThroughItem {
            turn_id: previous.id,
            item_id: channel.id,
        };
        let mut items = vec![
            initial,
            intermediate,
            boundary,
            channel,
            goal,
            text(&previous, 5, "First part."),
            text(&previous, 6, "Second part."),
            end,
        ];
        let path = vec![(previous.clone(), items.clone()), (next, vec![future])];
        let quotes = crate::compaction_history::quotes(&path, covered, 2048).unwrap();
        let quotes: Vec<serde_json::Value> = quotes
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            quotes,
            vec![
                serde_json::json!({"source":"user", "text":["最初的要求"]}),
                serde_json::json!({"source":"channel", "channel_id":"review", "sender":"Alice", "text":["Correction: keep \"this\" text"]}),
                serde_json::json!({"source":"final_answer", "text":["First part.", "Second part."]}),
            ]
        );
        items.truncate(4);
        let fork = turn(previous.session_id, Some(truncated));
        let fork_path = [(previous, items), (fork, vec![])];
        let quotes = crate::compaction_history::quotes(&fork_path, truncated, 2048).unwrap();
        assert_eq!(quotes.lines().count(), 2);
        assert!(!quotes.contains("final_answer"));
        assert!(crate::compaction_history::quotes(&fork_path, covered, 2048).is_err());
    }

    #[test]
    fn half_turn_summary_keeps_only_the_uncovered_tail_and_does_not_repeat_the_trigger() {
        let turn = turn(SessionId::new(), None);
        let first = incoming(&turn, 0, MessageSource::User, "first");
        let covered = text(&turn, 1, "covered output");
        let later = incoming(&turn, 2, MessageSource::User, "later input");
        let summary = item(
            &turn,
            3,
            ItemBody::Summary {
                progress: ItemSummary::Finished {
                    text: "handoff".into(),
                    covered: TurnCursor::ThroughItem {
                        turn_id: turn.id,
                        item_id: covered.id,
                    },
                    elapsed_seconds: 1,
                },
            },
        );
        let result = project(
            &[(
                turn.clone(),
                vec![first, covered, later, summary, text(&turn, 4, "tail")],
            )],
            Some(turn.id),
            "route",
            "openai",
            "model",
            8000,
        )
        .unwrap();
        assert_eq!(result.model.summary(), Some("handoff"));
        let (input, items) = result.model.current().unwrap();
        assert_eq!(input, &ModelContext::continuation_input());
        assert!(
            matches!(items[0].as_ref(), ModelItem::Input(input) if input.text() == "later input")
        );
        assert!(matches!(items[1].as_ref(), ModelItem::Text(text) if text == "tail"));
        assert_eq!(items.len(), 2);
    }
    #[test]
    fn whole_history_summary_preserves_current_input_and_rejects_foreign_or_future_coverage() {
        let mut previous = turn(SessionId::new(), None);
        previous.state = TurnState::Finished {
            execution: TurnKind::Conversation,
            parent: None,
            started_at: "2026-11-17T00:00:00Z".into(),
            finished_at: "2026-11-17T00:00:01Z".into(),
            result: TurnResult::Cancelled,
            usage: Usage::default(),
            consumed_through: None,
        };
        let current = turn(
            previous.session_id,
            Some(TurnCursor::EndOfTurn {
                turn_id: previous.id,
            }),
        );
        let summary = item(
            &current,
            1,
            ItemBody::Summary {
                progress: ItemSummary::Finished {
                    text: "history summary".into(),
                    covered: TurnCursor::EndOfTurn {
                        turn_id: previous.id,
                    },
                    elapsed_seconds: 1,
                },
            },
        );
        let mut path = vec![
            (
                previous.clone(),
                vec![
                    incoming(&previous, 0, MessageSource::User, "old"),
                    text(&previous, 1, "old output"),
                ],
            ),
            (
                current.clone(),
                vec![incoming(&current, 0, MessageSource::User, "new"), summary],
            ),
        ];
        let result = project(&path, Some(current.id), "route", "openai", "model", 8000).unwrap();
        assert!(result.model.history().is_empty());
        assert_eq!(result.model.current().unwrap().0.text(), "new");
        if let ItemBody::Summary {
            progress: ItemSummary::Finished { covered, .. },
        } = &mut path[1].1[1].body
        {
            *covered = TurnCursor::ThroughItem {
                turn_id: current.id,
                item_id: ItemId::new(),
            };
        }
        assert!(project(&path, Some(current.id), "route", "openai", "model", 8000).is_err());
        path[1].0.session_id = SessionId::new();
        assert!(project(&path, Some(current.id), "route", "openai", "model", 8000).is_err());
    }
    #[test]
    fn empty_compaction_has_no_synthetic_input_and_preserves_its_real_execution_facts() {
        let session = SessionId::new();
        let mut compaction = turn(session, None);
        compaction.state = TurnState::Running {
            execution: TurnKind::Compaction,
            parent: None,
            started_at: "2026-11-17T00:00:00Z".into(),
            usage: Usage::default(),
            consumed_through: None,
        };
        let running = vec![(compaction.clone(), vec![])];
        let context = project(
            &running,
            Some(compaction.id),
            "route",
            "openai",
            "model",
            8000,
        )
        .unwrap();
        assert!(context.model.history().is_empty());
        assert!(context.model.current().is_none());
        assert!(context.compaction.is_none());
        let usage = Usage {
            input_tokens: 4,
            output_tokens: 0,
            generation_ms: 3,
        };
        compaction.state = TurnState::Finished {
            execution: TurnKind::Compaction,
            parent: None,
            started_at: "2026-11-17T00:00:00Z".into(),
            finished_at: "2026-11-17T00:00:01Z".into(),
            result: TurnResult::Failed("preparation before Summary".into()),
            usage,
            consumed_through: None,
        };
        let path = vec![(compaction.clone(), vec![])];
        let context = project(&path, None, "route", "openai", "model", 8000).unwrap();
        assert!(context.model.history().is_empty());
        assert!(context.model.current().is_none());
        assert!(context.compaction.is_none());
        assert_eq!(
            path[0].0, compaction,
            "projection must not synthesize a successful run or rewrite usage"
        );
        let current = turn(
            session,
            Some(TurnCursor::EndOfTurn {
                turn_id: compaction.id,
            }),
        );
        let summary = item(
            &current,
            1,
            ItemBody::Summary {
                progress: ItemSummary::Finished {
                    text: "confirmed history boundary".into(),
                    covered: TurnCursor::EndOfTurn {
                        turn_id: compaction.id,
                    },
                    elapsed_seconds: 1,
                },
            },
        );
        let path = vec![
            (compaction, vec![]),
            (
                current.clone(),
                vec![
                    incoming(&current, 0, MessageSource::User, "new input"),
                    summary,
                ],
            ),
        ];
        let context = project(&path, Some(current.id), "route", "openai", "model", 8000).unwrap();
        assert!(context.model.history().is_empty());
        assert_eq!(context.model.current().unwrap().0.text(), "new input");
        assert_eq!(context.model.summary(), Some("confirmed history boundary"));
    }
    #[test]
    fn an_empty_failed_compaction_between_conversations_is_not_an_extra_model_exchange() {
        let session = SessionId::new();
        let mut previous = turn(session, None);
        previous.state = TurnState::Finished {
            execution: TurnKind::Conversation,
            parent: None,
            started_at: "2026-11-17T00:00:00Z".into(),
            finished_at: "2026-11-17T00:00:01Z".into(),
            result: TurnResult::Cancelled,
            usage: Usage::default(),
            consumed_through: None,
        };
        let mut compaction = turn(
            session,
            Some(TurnCursor::EndOfTurn {
                turn_id: previous.id,
            }),
        );
        compaction.state = TurnState::Finished {
            execution: TurnKind::Compaction,
            parent: Some(TurnCursor::EndOfTurn {
                turn_id: previous.id,
            }),
            started_at: "2026-11-17T00:00:00Z".into(),
            finished_at: "2026-11-17T00:00:01Z".into(),
            result: TurnResult::Failed("no Summary produced".into()),
            usage: Usage::default(),
            consumed_through: None,
        };
        let current = turn(
            session,
            Some(TurnCursor::EndOfTurn {
                turn_id: compaction.id,
            }),
        );
        let mut path = vec![
            (
                previous.clone(),
                vec![
                    incoming(&previous, 0, MessageSource::User, "old input"),
                    text(&previous, 1, "old output"),
                ],
            ),
            (compaction.clone(), vec![]),
            (
                current.clone(),
                vec![incoming(&current, 0, MessageSource::User, "new input")],
            ),
        ];
        let before = path.clone();
        let context = project(&path, Some(current.id), "route", "openai", "model", 8000).unwrap();
        assert_eq!(context.model.history().len(), 1);
        assert_eq!(context.model.history()[0].0.text(), "old input");
        assert_eq!(context.model.current().unwrap().0.text(), "new input");
        assert_eq!(path, before);
        path[2].1.push(item(
            &current,
            1,
            ItemBody::Summary {
                progress: ItemSummary::Finished {
                    text: "covers the fixed empty failure boundary".into(),
                    covered: TurnCursor::EndOfTurn {
                        turn_id: compaction.id,
                    },
                    elapsed_seconds: 1,
                },
            },
        ));
        let summarized =
            project(&path, Some(current.id), "route", "openai", "model", 8000).unwrap();
        assert!(summarized.model.history().is_empty());
        assert_eq!(summarized.model.current().unwrap().0.text(), "new input");
    }
    #[test]
    fn bounded_history_compaction_plan_keeps_an_item_cursor_without_marking_it_current() {
        let mut previous = turn(SessionId::new(), None);
        previous.state = TurnState::Finished {
            execution: TurnKind::Conversation,
            parent: None,
            started_at: "2026-11-17T00:00:00Z".into(),
            finished_at: "2026-11-17T00:00:01Z".into(),
            result: TurnResult::Cancelled,
            usage: Usage::default(),
            consumed_through: None,
        };
        let cutoff = text(&previous, 1, "bounded output");
        let cursor = TurnCursor::ThroughItem {
            turn_id: previous.id,
            item_id: cutoff.id,
        };
        let current = turn(previous.session_id, Some(cursor));
        let path = vec![
            (
                previous.clone(),
                vec![
                    incoming(&previous, 0, MessageSource::User, "old input"),
                    cutoff,
                ],
            ),
            (
                current.clone(),
                vec![incoming(
                    &current,
                    0,
                    MessageSource::User,
                    &"large retained current ".repeat(500),
                )],
            ),
        ];
        let projected = project(&path, Some(current.id), "route", "openai", "model", 1000).unwrap();
        let plan = projected.compaction.unwrap();
        assert_eq!(plan.covered, cursor);
        assert!(
            !plan.execution,
            "a historical ThroughItem endpoint is not the current execution"
        );
        assert_eq!(plan.prefix.history(), projected.model.history());
        assert!(plan.prefix.current().is_none());
        assert!(projected.model.current().is_some());
    }
    #[test]
    fn fully_covered_finished_exchange_is_dropped_only_after_its_later_tail_is_known() {
        for has_tail in [false, true] {
            let mut previous = turn(SessionId::new(), None);
            previous.state = TurnState::Finished {
                execution: TurnKind::Conversation,
                parent: None,
                started_at: "2026-11-17T00:00:00Z".into(),
                finished_at: "2026-11-17T00:00:01Z".into(),
                result: TurnResult::Cancelled,
                usage: Usage::default(),
                consumed_through: None,
            };
            let covered = text(&previous, 1, "covered output");
            let mut items = vec![
                incoming(&previous, 0, MessageSource::User, "covered input"),
                covered.clone(),
                item(
                    &previous,
                    2,
                    ItemBody::Summary {
                        progress: ItemSummary::Finished {
                            text: "covered prefix".into(),
                            covered: TurnCursor::ThroughItem {
                                turn_id: previous.id,
                                item_id: covered.id,
                            },
                            elapsed_seconds: 1,
                        },
                    },
                ),
            ];
            if has_tail {
                items.push(text(&previous, 3, "uncovered later output"));
            }
            let current = turn(
                previous.session_id,
                Some(TurnCursor::EndOfTurn {
                    turn_id: previous.id,
                }),
            );
            let path = vec![
                (previous, items),
                (
                    current.clone(),
                    vec![incoming(&current, 0, MessageSource::User, "current input")],
                ),
            ];
            let projected =
                project(&path, Some(current.id), "route", "openai", "model", 8000).unwrap();
            assert_eq!(projected.model.summary(), Some("covered prefix"));
            assert_eq!(projected.model.current().unwrap().0.text(), "current input");
            assert_eq!(projected.model.history().len(), usize::from(has_tail));
            if has_tail {
                assert_eq!(
                    projected.model.history()[0].0.as_ref(),
                    &ModelContext::continuation_input()
                );
                assert!(
                    matches!(projected.model.history()[0].1.as_slice(), [item] if matches!(item.as_ref(), ModelItem::Text(text) if text == "uncovered later output"))
                );
            }
        }
    }
    #[test]
    fn a_finished_turn_loaded_only_through_an_item_does_not_prove_its_whole_end() {
        let mut previous = turn(SessionId::new(), None);
        previous.state = TurnState::Finished {
            execution: TurnKind::Conversation,
            parent: None,
            started_at: "2026-11-17T00:00:00Z".into(),
            finished_at: "2026-11-17T00:00:01Z".into(),
            result: TurnResult::Cancelled,
            usage: Usage::default(),
            consumed_through: None,
        };
        let cutoff = text(&previous, 1, "bounded output");
        let through = TurnCursor::ThroughItem {
            turn_id: previous.id,
            item_id: cutoff.id,
        };
        let current = turn(previous.session_id, Some(through));
        let summary = item(
            &current,
            1,
            ItemBody::Summary {
                progress: ItemSummary::Finished {
                    text: "summary".into(),
                    covered: TurnCursor::EndOfTurn {
                        turn_id: previous.id,
                    },
                    elapsed_seconds: 1,
                },
            },
        );
        let mut path = vec![
            (
                previous.clone(),
                vec![
                    incoming(&previous, 0, MessageSource::User, "old input"),
                    cutoff,
                ],
            ),
            (
                current.clone(),
                vec![
                    incoming(&current, 0, MessageSource::User, "new input"),
                    summary,
                ],
            ),
        ];
        assert!(project(&path, Some(current.id), "route", "openai", "model", 8000).is_err());
        if let ItemBody::Summary {
            progress: ItemSummary::Finished { covered, .. },
        } = &mut path[1].1[1].body
        {
            *covered = through;
        }
        assert!(project(&path, Some(current.id), "route", "openai", "model", 8000).is_ok());
    }
}
