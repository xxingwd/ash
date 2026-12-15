use super::*;
use ash_core::{Content, ModelItem, ToolCall, ToolCallId};

type Attempt = Vec<Result<ModelEvent, ProtocolError>>;

/// A deterministic final-request estimator and actual-attempt recorder. No LLM
/// output or quality claim is inferred from these synthetic budget fixtures.
struct Measured {
    estimate: Box<dyn Fn(&ModelRequest) -> usize + Send + Sync>,
    shared_head: Option<usize>,
    attempts: Mutex<VecDeque<Attempt>>,
    prepared: Mutex<Vec<ModelRequest>>,
    started: Mutex<Vec<ModelRequest>>,
}

impl Measured {
    fn new(
        estimate: impl Fn(&ModelRequest) -> usize + Send + Sync + 'static,
        attempts: Vec<Attempt>,
    ) -> Self {
        Self {
            estimate: Box::new(estimate),
            shared_head: None,
            attempts: Mutex::new(attempts.into()),
            prepared: Mutex::new(Vec::new()),
            started: Mutex::new(Vec::new()),
        }
    }

    fn with_shared_head(mut self, tokens: usize) -> Self {
        self.shared_head = Some(tokens);
        self
    }
}

fn is_summary(request: &ModelRequest) -> bool {
    request.system.as_deref() == Some(compaction::SYSTEM_PROMPT)
}

impl ModelClient for Measured {
    fn prepare(&self, request: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
        let input_tokens = (self.estimate)(&request);
        self.prepared.lock().unwrap().push(request.clone());
        let prefix = self.shared_head.map(|head| {
            let head = head.min(input_tokens);
            PromptPrefix::new(
                "test".into(),
                vec![
                    (0, head * 4),
                    (input_tokens as u64, (input_tokens - head) * 4),
                ],
            )
        });
        let mut prepared = PreparedModelRequest::with_estimate(
            RequestEstimate {
                input_tokens,
                output_reserve: None,
                payload_bytes: None,
                version: ash_core::REQUEST_ESTIMATE_VERSION,
            },
            move || self.stream(request.clone()),
        )
        .with_budget_key("deterministic-budget-fixture".into());
        if let Some(prefix) = prefix {
            prepared = prepared.with_prompt_prefix(prefix);
        }
        Ok(prepared)
    }

    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.started.lock().unwrap().push(request);
        let events = self
            .attempts
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected actual model attempt");
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

fn completed(text: &str) -> Attempt {
    vec![
        Ok(ModelEvent::Text(text.into())),
        Ok(ModelEvent::Stop(StopReason::EndTurn)),
    ]
}

fn agent_with_budget(budget: usize) -> Agent {
    Agent::new(ash_core::ModelId::new("test"), vec![]).with_max_context_tokens(budget)
}

fn text_prefix() -> ModelContext {
    let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
    prefix.push(
        Input::user("old text task"),
        vec![Arc::new(ModelItem::Text("old evidence".into()))],
    );
    prefix
}

fn image_input(text: &str) -> Input {
    Input {
        content: vec![
            Content::Text(text.into()),
            Content::Image {
                media_type: "image/png".into(),
                data: vec![1, 2, 3].into(),
            },
        ],
    }
}

async fn accept_commit(receiver: &mut TestReceiver) -> Vec<Part> {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), receiver.recv())
            .await
            .expect("runner did not reach confirmation")
            .expect("expected confirmation");
        if let TestEvent::Commit(commit) = event {
            let parts = commit.parts.clone();
            commit.reply.send(Ok(commit.parts.into())).unwrap();
            return parts;
        }
    }
}

const OLD_RESULT_MIDDLE: &str = "unique diagnostic in the middle";

fn long_tool_history() -> ModelContext {
    let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
    prefix.push(
        Input::user("previous task"),
        vec![Arc::new(ModelItem::ToolCall(ToolCall {
            id: ToolCallId::from_provider("historical-read"),
            name: "read".into(),
            arguments: serde_json::json!({"path": "diagnostics.txt"}),
            result: Ok(format!(
                "{}{}{}",
                "a".repeat(4500),
                OLD_RESULT_MIDDLE,
                "z".repeat(4500)
            )
            .into()),
        }))],
    );
    prefix
}

fn historical_tool_text(context: &ModelContext) -> &str {
    &context.history()[0].1[0]
        .tool_call()
        .unwrap()
        .result
        .as_ref()
        .unwrap()
        .text
}

#[tokio::test]
async fn tool_pruning_sends_one_request_and_calibrates_only_the_sent_projection() {
    let mut answer = completed("continued without a summary");
    answer.insert(
        0,
        Ok(ModelEvent::Usage(ModelUsage {
            input_tokens: Some(4000),
            output_tokens: Some(8),
            complete: true,
            ..ModelUsage::default()
        })),
    );
    let model = Measured::new(
        |request| {
            if historical_tool_text(&request.context).contains(OLD_RESULT_MIDDLE) {
                10_000
            } else {
                3900
            }
        },
        vec![answer],
    )
    .with_shared_head(3800);
    let prefix = long_tool_history();
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(10_000),
        prefix
            .clone()
            .with_current(Input::user("next task"), vec![]),
    );
    runner.state.compaction = Some(Arc::new(CompactionPlan {
        covered: ash_core::TurnCursor::EndOfTurn {
            turn_id: TurnId::new(),
        },
        execution: false,
        prefix,
    }));
    let (result, parts) = tokio::join!(runner.run_loop(), accept_commit(&mut receiver));
    assert_eq!(result.unwrap(), TurnResult::Stopped(StopReason::EndTurn));
    assert_eq!(runner.stats.preparations, 2);
    let started = model.started.lock().unwrap();
    let [sent] = started.as_slice() else {
        panic!("expected one normal request")
    };
    assert!(historical_tool_text(&sent.context).contains("omitted from historical tool result"));
    assert!(historical_tool_text(&runner.state.context).contains(OLD_RESULT_MIDDLE));
    assert!(runner.state.compaction.is_some());
    let checkpoint = parts
        .iter()
        .find_map(|part| match &part.body {
            PartBody::Output(ash_core::ItemBody::ResponseEnd { budget }) => budget.as_ref(),
            _ => None,
        })
        .expect("observed input on the sent request");
    assert_eq!(checkpoint.estimated_input, 3900);
    assert_eq!(
        checkpoint.scope,
        RequestScope::capture(
            sent.view(),
            &runner.events.route,
            Some("deterministic-budget-fixture")
        )
    );
    let prepared = model.prepared.lock().unwrap();
    let estimate = RequestEstimate {
        input_tokens: 10_000,
        output_reserve: None,
        payload_bytes: None,
        version: ash_core::REQUEST_ESTIMATE_VERSION,
    };
    assert_eq!(
        checkpoint.calibrated_tokens(
            prepared[0].view(),
            &runner.events.route,
            Some("deterministic-budget-fixture"),
            estimate,
        ),
        None,
        "usage for the pruned request must not calibrate the unpruned prefix",
    );
}

#[tokio::test]
async fn two_requests_can_reuse_the_same_light_projection_without_installing_a_summary() {
    let model = Measured::new(
        |request| {
            if historical_tool_text(&request.context).contains(OLD_RESULT_MIDDLE) {
                10_000
            } else {
                3900
            }
        },
        vec![completed("first"), completed("second")],
    )
    .with_shared_head(3800);
    let prefix = long_tool_history();
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(10_000),
        prefix.with_current(Input::user("next task"), vec![]),
    );
    let requests = async {
        for _ in 0..2 {
            let candidate = runner
                .prepare_conversation(runner.request(runner.state.context.clone()))
                .unwrap();
            assert!(
                candidate.tokens <= compaction::light_target(candidate.wire_input_budget(10_000))
            );
            let (response, _, _) = runner.conversation_response(candidate).await.unwrap();
            assert!(matches!(response, ModelResponse::Stopped { .. }));
        }
    };
    tokio::time::timeout(Duration::from_secs(3), async {
        tokio::select! {
            () = requests => {},
            () = async { while receiver.recv().await.is_some() {} } => panic!("host closed early"),
        }
    })
    .await
    .unwrap();
    let started = model.started.lock().unwrap();
    let [first, second] = started.as_slice() else {
        panic!("two ordinary requests")
    };
    assert_eq!(
        historical_tool_text(&first.context),
        historical_tool_text(&second.context)
    );
    assert!(historical_tool_text(&runner.state.context).contains(OLD_RESULT_MIDDLE));
    assert!(runner.state.context.summary().is_none());
}

#[tokio::test]
async fn soft_pressure_rejects_expensive_light_clip_and_keeps_the_safe_original() {
    let model = Measured::new(
        |request| {
            if historical_tool_text(&request.context).contains(OLD_RESULT_MIDDLE) {
                9000
            } else {
                3900
            }
        },
        vec![completed("continued in the original window")],
    )
    .with_shared_head(100);
    let prefix = long_tool_history();
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(10_000),
        prefix
            .clone()
            .with_current(Input::user("next task"), vec![]),
    );
    runner.state.compaction = Some(Arc::new(CompactionPlan {
        covered: ash_core::TurnCursor::EndOfTurn {
            turn_id: TurnId::new(),
        },
        execution: false,
        prefix,
    }));
    let (result, _) = tokio::join!(runner.run_loop(), accept_commit(&mut receiver));
    assert_eq!(result.unwrap(), TurnResult::Stopped(StopReason::EndTurn));
    assert_eq!(runner.stats.preparations, 2);
    let started = model.started.lock().unwrap();
    let [sent] = started.as_slice() else {
        panic!("expected a single ordinary request")
    };
    assert!(historical_tool_text(&sent.context).contains(OLD_RESULT_MIDDLE));
}

#[tokio::test]
async fn near_capacity_light_clip_without_enough_headroom_falls_back_to_summary() {
    let model = Measured::new(
        |request| {
            if is_summary(request) || request.context.summary().is_some() {
                2000
            } else if historical_tool_text(&request.context).contains(OLD_RESULT_MIDDLE) {
                9700
            } else {
                7800
            }
        },
        vec![completed("handoff"), completed("continued answer")],
    )
    .with_shared_head(7700);
    let prefix = long_tool_history();
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(10_000),
        prefix
            .clone()
            .with_current(Input::user("next task"), vec![]),
    );
    runner.state.compaction = Some(Arc::new(CompactionPlan {
        covered: ash_core::TurnCursor::EndOfTurn {
            turn_id: TurnId::new(),
        },
        execution: false,
        prefix,
    }));
    let serve = async {
        accept_commit(&mut receiver).await;
        accept_commit(&mut receiver).await;
    };
    let (result, ()) = tokio::join!(runner.run_loop(), serve);
    assert_eq!(result.unwrap(), TurnResult::Stopped(StopReason::EndTurn));
    assert_eq!(runner.stats.preparations, 4);
    let started = model.started.lock().unwrap();
    let [summary, sent] = started.as_slice() else {
        panic!("expected summary then normal request")
    };
    assert!(is_summary(summary));
    assert!(summary
        .context
        .current()
        .unwrap()
        .0
        .text()
        .contains(OLD_RESULT_MIDDLE));
    assert_eq!(sent.context.summary(), Some("handoff"));
}

#[tokio::test]
async fn overflowing_current_images_use_the_confirmed_execution_plan() {
    let model = Measured::new(
        |request| {
            if is_summary(request) || request.context.summary().is_some() {
                20
            } else {
                101
            }
        },
        vec![completed("handoff"), completed("visual answer")],
    );
    let prefix = text_prefix();
    let current = image_input("inspect this original image");
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(100),
        prefix.clone().with_current(
            current.clone(),
            vec![Arc::new(ModelItem::Text("confirmed".into()))],
        ),
    );
    let cursor = PartId::new();
    runner.confirmed_tail = Some(ItemId::from(uuid::Uuid::from(cursor)));
    let covered = TurnId::new();
    runner.state.compaction = Some(Arc::new(CompactionPlan {
        covered: ash_core::TurnCursor::EndOfTurn { turn_id: covered },
        execution: false,
        prefix,
    }));
    let serve = async {
        let summary = accept_commit(&mut receiver).await;
        accept_commit(&mut receiver).await;
        summary
    };
    let (result, summary) = tokio::join!(runner.run_loop(), serve);
    assert_eq!(result.unwrap(), TurnResult::Stopped(StopReason::EndTurn));
    assert!(matches!(&summary[0].body,
        PartBody::Output(ash_core::ItemBody::Summary { progress: ash_core::ItemSummary::Finished { covered: ash_core::TurnCursor::ThroughItem { turn_id, item_id }, .. } })
        if *turn_id == runner.committer.turn_id && uuid::Uuid::from(*turn_id) != uuid::Uuid::from(covered) && *item_id == ItemId::from(uuid::Uuid::from(cursor))));
    let started = model.started.lock().unwrap();
    assert_eq!(started.len(), 2);
    assert!(is_summary(&started[0]));
    let summary_input = started[0].context.current().unwrap().0;
    assert!(summary_input.content.contains(&current.content[1]));
    assert!(summary_input.text().contains("old text task"));
    assert!(summary_input.text().contains("inspect this original image"));
    assert!(summary_input.text().contains("confirmed"));
    assert_eq!(
        started[1].context.current().unwrap().0,
        &ModelContext::continuation_input()
    );
    assert!(started[1].context.history().is_empty());
}

#[tokio::test]
async fn earliest_history_image_compacts_near_capacity_and_continues() {
    let model = Measured::new(
        |request| {
            if is_summary(request) || request.context.summary().is_some() {
                20
            } else {
                97
            }
        },
        vec![completed("visual handoff"), completed("continued answer")],
    );
    let original = image_input("original visual requirement");
    let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
    prefix.push(
        original.clone(),
        vec![Arc::new(ModelItem::Text("old visual evidence".into()))],
    );
    let current = Input::user("recent requirement ".repeat(20));
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(100),
        prefix.clone().with_current(current.clone(), vec![]),
    );
    let count = compaction::history_prefix_len(&runner.state.context, 100, |tail| {
        Ok(ash_core::estimate_request_tokens(
            runner.request(tail.clone()).view(),
        ))
    })
    .unwrap();
    assert_eq!(
        count, 1,
        "an image in the earliest exchange must not block the prefix"
    );
    let covered = TurnId::new();
    runner.state.compaction = Some(Arc::new(CompactionPlan {
        covered: ash_core::TurnCursor::EndOfTurn { turn_id: covered },
        execution: false,
        prefix,
    }));
    let serve = async {
        let summary = accept_commit(&mut receiver).await;
        accept_commit(&mut receiver).await;
        summary
    };
    let (result, summary) = tokio::join!(runner.run_loop(), serve);
    assert_eq!(result.unwrap(), TurnResult::Stopped(StopReason::EndTurn));
    assert!(matches!(&summary[0].body,
        PartBody::Output(ash_core::ItemBody::Summary { progress: ash_core::ItemSummary::Finished { covered: ash_core::TurnCursor::EndOfTurn { turn_id }, .. } })
        if uuid::Uuid::from(*turn_id) == uuid::Uuid::from(covered)));
    let started = model.started.lock().unwrap();
    assert_eq!(
        started.len(),
        2,
        "summarize before sending the near-capacity request"
    );
    assert!(is_summary(&started[0]));
    let summary_input = started[0].context.current().unwrap().0;
    assert!(summary_input.content.contains(&original.content[1]));
    assert!(summary_input.text().contains("old visual evidence"));
    assert!(!summary_input.text().contains("recent requirement"));
    assert_eq!(started[1].context.summary(), Some("visual handoff"));
    assert_eq!(started[1].context.current().unwrap().0, &current);
}

#[tokio::test]
async fn duplicate_first_two_summary_prompts_do_not_skip_a_smaller_third_candidate() {
    let model = Measured::new(
        |request| {
            if request.context.current().unwrap().0.text().len() > 1200 {
                8001
            } else {
                20
            }
        },
        vec![completed("bounded handoff")],
    );
    let mut prefix = ModelContext::default();
    prefix.push(
        Input::user("preserve this constraint"),
        vec![Arc::new(ModelItem::ToolCall(ToolCall {
            id: ToolCallId::from_provider("large-result"),
            name: "read".into(),
            arguments: serde_json::json!({"path":"evidence.txt"}),
            result: Ok(ToolOutput::from("x".repeat(1500))),
        }))],
    );
    let plan = CompactionPlan {
        covered: ash_core::TurnCursor::EndOfTurn {
            turn_id: TurnId::new(),
        },
        execution: false,
        prefix,
    };
    let (mut runner, _) = confirmation_runner(
        &model,
        agent_with_budget(8000),
        ModelContext::default().with_current(Input::user("task"), vec![]),
    );
    let result = runner.compact_text(&plan, 8000).await.unwrap();
    assert_eq!(result, "bounded handoff");
    let prepared = model.prepared.lock().unwrap();
    assert_eq!(
        prepared.len(),
        2,
        "identical step 1 must not prepare or send again"
    );
    assert!(!prepared[0]
        .context
        .current()
        .unwrap()
        .0
        .text()
        .contains("omitted from tool body"));
    assert!(prepared[1]
        .context
        .current()
        .unwrap()
        .0
        .text()
        .contains("omitted from tool body"));
    assert_eq!(model.started.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn confirmed_inbox_batch_streams_the_request_admitted_before_confirmation() {
    let estimates = AtomicUsize::new(0);
    let model = Measured::new(
        move |_| {
            if estimates.fetch_add(1, Ordering::SeqCst) == 0 {
                20
            } else {
                101 // A second preparation would reject the already confirmed batch.
            }
        },
        vec![completed("answer")],
    );
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(100),
        ModelContext::default()
            .with_baseline(vec![], String::new())
            .with_current(Input::user("initial task"), vec![]),
    );
    runner.events = runner.events.with_inbox();
    let receipt = PartId::new();
    let serve = async {
        let EngineEvent::Inbox { reply, .. } = receiver.receiver.recv().await.unwrap() else {
            panic!("expected inbox read");
        };
        assert!(reply
            .send(Ok(Some(InputBatch {
                part_id: receipt,
                inputs: vec![InboxInput {
                    id: ItemId::new(),
                    content: Arc::new(Input::user("supplement")),
                }],
            })))
            .is_ok());
        let received = accept_commit(&mut receiver).await;
        assert!(received.iter().any(|part| part.id == receipt));
        accept_commit(&mut receiver).await;
        let EngineEvent::CloseInbox { reply, .. } = receiver.receiver.recv().await.unwrap() else {
            panic!("expected inbox close");
        };
        reply.send(Ok(())).unwrap();
    };
    let (result, ()) = tokio::join!(runner.run_loop(), serve);
    assert_eq!(result.unwrap(), TurnResult::Stopped(StopReason::EndTurn));
    assert_eq!(runner.stats.preparations, 1);
    assert_eq!(runner.stats.capacity_requests, 1);
    let started = model.started.lock().unwrap();
    assert!(
        matches!(started.as_slice(), [request] if request.context.current().is_some_and(|(_, items)|
        matches!(items, [item] if matches!(item.as_ref(), ModelItem::Input(input) if input.text() == "supplement"))))
    );
}

#[tokio::test]
async fn oversized_pending_batch_is_not_consumed_or_compacted_repeatedly() {
    let model = Measured::new(
        |request| {
            if is_summary(request) {
                return 20;
            }
            if request.context.current().unwrap().1.iter().any(|item| {
                matches!(item.as_ref(), ModelItem::Input(input) if input.text() == "PENDING oversized batch")
            }) { 9000 } else if request.context.summary().is_some() { 100 } else { 7000 }
        },
        vec![completed("handoff")],
    );
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(8000),
        ModelContext::default()
            .with_baseline(vec![], String::new())
            .with_current(
                Input::user("confirmed task"),
                vec![Arc::new(ModelItem::Text("confirmed evidence".into()))],
            ),
    );
    runner.confirmed_tail = Some(ItemId::new());
    runner.events = runner.events.with_inbox();
    let receipt = PartId::new();
    let input = Arc::new(Input::user("PENDING oversized batch"));
    let serve = async {
        let EngineEvent::Inbox { reply, .. } = receiver.receiver.recv().await.unwrap() else {
            panic!("expected inbox read");
        };
        assert!(reply
            .send(Ok(Some(InputBatch {
                part_id: receipt,
                inputs: vec![InboxInput {
                    id: ItemId::new(),
                    content: input.clone()
                }],
            })))
            .is_ok());
        accept_commit(&mut receiver).await
    };
    let (result, committed) = tokio::join!(runner.receive(), serve);
    assert!(matches!(
        result,
        Err(AshError::Config(error)) if error
            .downcast_ref::<compaction::CompactionError>()
            .is_some_and(|error| matches!(error, compaction::CompactionError::InputLimit { tokens: 9000, budget: 7920 }))
    ));
    assert!(committed
        .iter()
        .all(|part| part.id != receipt && !matches!(part.body, PartBody::Received { .. })));
    assert_eq!(runner.state.context.summary(), Some("handoff"));
    assert!(!runner
        .state
        .context
        .current()
        .unwrap()
        .1
        .iter()
        .any(|item| matches!(item.as_ref(), ModelItem::Input(_))));
    assert_eq!(input.text(), "PENDING oversized batch");
    assert_eq!(model.started.lock().unwrap().len(), 1);
    assert!(receiver.try_recv().is_err());
}

#[tokio::test]
async fn inbox_overflow_compacts_image_history_before_receipt_and_preserves_recent_tail() {
    let model = Measured::new(
        |request| {
            if is_summary(request) {
                20
            } else if request.context.summary().is_some() {
                100
            } else if request.context.current().unwrap().1.iter().any(|item| {
                matches!(item.as_ref(), ModelItem::Input(input) if input.text() == "PENDING inbox task")
            }) {
                9000
            } else {
                7000
            }
        },
        vec![completed("visual execution handoff")],
    );
    let original = image_input("old visual requirement");
    let mut history = ModelContext::default().with_baseline(vec![], String::new());
    history.push(
        original.clone(),
        vec![Arc::new(ModelItem::Text("history evidence".into()))],
    );
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(8000),
        history.with_current(Input::user("current goal"), vec![]),
    );
    let old = format!("OLD {}", "a".repeat(10000));
    let recent = format!("RECENT {}", "b".repeat(6000));
    let (result, first) = tokio::join!(
        runner.output(vec![Part::text(&old)], false, None),
        accept_commit(&mut receiver)
    );
    result.unwrap();
    let cursor = first
        .iter()
        .find(|part| {
            matches!(
                part.body,
                PartBody::Output(ash_core::ItemBody::ResponseEnd { .. })
            )
        })
        .unwrap()
        .id;
    let (result, _) = tokio::join!(
        runner.output(vec![Part::text(&recent)], false, None),
        accept_commit(&mut receiver)
    );
    result.unwrap();
    runner.events = runner.events.with_inbox();
    let receipt = PartId::new();
    let input_id = ItemId::new();
    let pending = Arc::new(Input::user("PENDING inbox task"));
    let serve = async {
        let EngineEvent::Inbox { reply, .. } = receiver.receiver.recv().await.unwrap() else {
            panic!("expected inbox read");
        };
        assert!(reply
            .send(Ok(Some(InputBatch {
                part_id: receipt,
                inputs: vec![InboxInput {
                    id: input_id,
                    content: pending.clone()
                }],
            })))
            .is_ok());
        let summary = accept_commit(&mut receiver).await;
        assert!(summary
            .iter()
            .all(|part| part.id != receipt && !matches!(part.body, PartBody::Received { .. })));
        let received = accept_commit(&mut receiver).await;
        assert!(received.iter().any(|part| part.id == receipt
            && matches!(&part.body, PartBody::Received { input_ids } if input_ids == &[input_id])));
        summary
    };
    let (result, summary) = tokio::join!(runner.receive(), serve);
    assert!(result.unwrap().is_some());
    assert!(matches!(&summary[0].body,
        PartBody::Output(ash_core::ItemBody::Summary { progress: ash_core::ItemSummary::Finished { covered: ash_core::TurnCursor::ThroughItem { turn_id, item_id }, .. } })
        if *turn_id == runner.committer.turn_id && *item_id == ItemId::from(uuid::Uuid::from(cursor))));
    let (_, items) = runner.state.context.current().unwrap();
    assert!(items
        .iter()
        .any(|item| matches!(item.as_ref(), ModelItem::Text(text) if text == &recent)));
    assert_eq!(
        items
            .iter()
            .filter(|item| matches!(item.as_ref(), ModelItem::Input(input) if input == &pending))
            .count(),
        1
    );
    assert!(!items
        .iter()
        .any(|item| matches!(item.as_ref(), ModelItem::Text(text) if text == &old)));
    assert!(runner.state.context.history().is_empty());
    let started = model.started.lock().unwrap();
    assert_eq!(started.len(), 1);
    assert!(is_summary(&started[0]));
    let summary_input = started[0].context.current().unwrap().0;
    assert!(summary_input.content.contains(&original.content[1]));
    assert!(summary_input.text().contains("OLD "));
    assert!(summary_input.text().contains("history evidence"));
    assert!(!summary_input.text().contains("RECENT "));
    assert!(!summary_input.text().contains("PENDING inbox task"));
    assert!(receiver.try_recv().is_err());
}

#[tokio::test]
async fn partial_execution_uses_the_real_confirmed_boundary_and_preserves_recent_and_appended_text()
{
    let model = Measured::new(
        |request| {
            if is_summary(request) {
                20
            } else if request.context.summary().is_some() {
                100
            } else {
                7000
            }
        },
        vec![completed("handoff with exact goal")],
    );
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(8000),
        ModelContext::default()
            .with_baseline(vec![], String::new())
            .with_current(Input::user("exact goal"), vec![]),
    );
    let old = format!("OLD {}", "a".repeat(10000));
    let recent = format!("RECENT {}", "b".repeat(6000));
    let (result, first) = tokio::join!(
        runner.output(vec![Part::text(&old)], false, None),
        accept_commit(&mut receiver)
    );
    result.unwrap();
    let cursor = first
        .iter()
        .find(|part| {
            matches!(
                part.body,
                PartBody::Output(ash_core::ItemBody::ResponseEnd { .. })
            )
        })
        .unwrap()
        .id;
    let (result, _) = tokio::join!(
        runner.output(vec![Part::text(&recent)], false, None),
        accept_commit(&mut receiver)
    );
    result.unwrap();
    let plan = runner.current_compaction(8000).unwrap().unwrap();
    assert_eq!(
        plan.covered,
        ash_core::TurnCursor::ThroughItem {
            turn_id: runner.committer.turn_id,
            item_id: uuid::Uuid::from(cursor).into(),
        }
    );
    assert!(plan.execution);
    assert_eq!(plan.prefix.history().last().unwrap().1.len(), 2);
    let (result, _) = tokio::join!(
        runner.output(vec![Part::text("APPENDED after planning")], false, None),
        accept_commit(&mut receiver)
    );
    result.unwrap();
    runner.state.compaction = Some(plan);
    let (result, summary) = tokio::join!(runner.compact(), accept_commit(&mut receiver));
    result.unwrap();
    assert!(
        matches!(&summary[0].body, PartBody::Output(ash_core::ItemBody::Summary { progress: ash_core::ItemSummary::Finished { covered: ash_core::TurnCursor::ThroughItem { item_id, .. }, .. } }) if *item_id == ItemId::from(uuid::Uuid::from(cursor)))
    );
    let (_, items) = runner.state.context.current().unwrap();
    let texts = items
        .iter()
        .filter_map(|item| match item.as_ref() {
            ModelItem::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(texts, vec![recent.as_str(), "APPENDED after planning"]);
    let started = model.started.lock().unwrap();
    let prompt = started[0].context.current().unwrap().0.text();
    assert!(prompt.contains("OLD "));
    assert!(
        !prompt.contains("RECENT "),
        "recent content must not enter the covered prefix"
    );
    assert!(!prompt.contains("APPENDED after planning"));
}

#[tokio::test]
async fn no_gain_confirms_summary_failure_without_installing_the_candidate() {
    let model = Measured::new(
        |request| if is_summary(request) { 20 } else { 60 },
        vec![completed("larger handoff")],
    );
    let (mut runner, mut receiver) = compaction_runner(&model);
    runner.agent = agent_with_budget(100);
    let original = runner.state.context.clone();
    let plan = runner.state.compaction.clone().unwrap();
    let (result, committed) = tokio::join!(runner.compact(), accept_commit(&mut receiver));
    assert!(
        matches!(result, Err(AshError::Config(error)) if error.downcast_ref::<compaction::CompactionError>().or_else(|| error.source()?.downcast_ref::<compaction::CompactionError>()).is_some_and(|error| matches!(error, compaction::CompactionError::InsufficientGain { .. })))
    );
    assert!(
        matches!(committed.as_slice(), [Part { body: PartBody::Output(ash_core::ItemBody::Summary { progress: ash_core::ItemSummary::Failed { error, .. } }), .. }] if error.contains("insufficient compaction gain"))
    );
    assert_eq!(runner.state.context, original);
    assert!(Arc::ptr_eq(
        runner.state.compaction.as_ref().unwrap(),
        &plan
    ));
    assert_eq!(model.started.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn retry_checkpoint_uses_only_the_final_attempt_and_requires_successful_confirmation() {
    for accept in [true, false] {
        let model = Measured::new(
            |_| 20,
            vec![
                vec![
                    Ok(ModelEvent::Text("discarded retry output".into())),
                    Ok(ModelEvent::Usage(ModelUsage {
                        input_tokens: Some(999),
                        output_tokens: Some(9),
                        complete: true,
                        ..Default::default()
                    })),
                    Err(ProtocolError::Request("retry transport".into())),
                ],
                vec![
                    Ok(ModelEvent::Text("final answer".into())),
                    Ok(ModelEvent::Usage(ModelUsage {
                        input_tokens: Some(7),
                        output_tokens: Some(2),
                        complete: true,
                        ..Default::default()
                    })),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ],
            ],
        );
        let (mut runner, mut receiver) = confirmation_runner(
            &model,
            agent_with_budget(1000),
            ModelContext::default()
                .with_baseline(vec![], String::new())
                .with_current(Input::user("task"), vec![]),
        );
        let original = runner.state.context.clone();
        let serve = async {
            loop {
                let event = tokio::time::timeout(Duration::from_secs(10), receiver.recv())
                    .await
                    .expect("retry did not reach confirmation")
                    .expect("expected retry confirmation");
                if let TestEvent::Commit(commit) = event {
                    assert_eq!(commit.usage.input_tokens, 1006);
                    assert_eq!(commit.usage.output_tokens, 11);
                    let checkpoint = commit
                        .parts
                        .iter()
                        .find_map(|part| match &part.body {
                            PartBody::Output(ash_core::ItemBody::ResponseEnd { budget }) => {
                                budget.as_ref()
                            }
                            _ => None,
                        })
                        .unwrap();
                    assert_eq!(checkpoint.observed_input, 7);
                    assert_eq!(checkpoint.estimated_input, 20);
                    assert!(!commit.parts.iter().any(|part| part
                        .body
                        .text()
                        .is_some_and(|text| text.contains("discarded"))));
                    let result = if accept {
                        Ok(commit.parts.into())
                    } else {
                        Err(AppError::StorageUnavailable.into())
                    };
                    commit.reply.send(result).unwrap();
                    break;
                }
            }
        };
        let (result, ()) = tokio::join!(runner.run_loop(), serve);
        if accept {
            assert_eq!(result.unwrap(), TurnResult::Stopped(StopReason::EndTurn));
            assert_eq!(
                runner
                    .state
                    .context
                    .budget_checkpoint()
                    .unwrap()
                    .observed_input,
                7
            );
        } else {
            assert!(matches!(
                result,
                Err(AshError::App(AppError::StorageUnavailable))
            ));
            assert_eq!(runner.state.context, original);
            assert!(runner.state.context.budget_checkpoint().is_none());
        }
        assert_eq!(runner.usage.input_tokens, 1006);
        assert_eq!(model.prepared.lock().unwrap().len(), 1);
        assert_eq!(model.started.lock().unwrap().len(), 2);
    }
}

fn context_limit() -> Attempt {
    vec![Err(ProtocolError::ContextLimit {
        message: "context_length_exceeded: maximum context length".into(),
    })]
}

#[tokio::test]
async fn successful_light_retry_after_provider_limit_does_not_start_a_summary() {
    let model = Measured::new(
        |request| {
            if historical_tool_text(&request.context).contains(OLD_RESULT_MIDDLE) {
                7600
            } else {
                7000
            }
        },
        vec![context_limit(), completed("continued")],
    )
    .with_shared_head(7000);
    let prefix = long_tool_history();
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(10_000),
        prefix.with_current(Input::user("next task"), vec![]),
    );
    let (result, parts) = tokio::join!(runner.run_loop(), accept_commit(&mut receiver));
    assert_eq!(result.unwrap(), TurnResult::Stopped(StopReason::EndTurn));
    let started = model.started.lock().unwrap();
    let [before, after] = started.as_slice() else {
        panic!("one request and one lighter retry")
    };
    assert!(historical_tool_text(&before.context).contains(OLD_RESULT_MIDDLE));
    assert!(!historical_tool_text(&after.context).contains(OLD_RESULT_MIDDLE));
    assert!(!parts.iter().any(|part| matches!(
        part.body,
        PartBody::Output(ash_core::ItemBody::Summary { .. })
    )));
}

#[tokio::test]
async fn actual_context_rejection_allows_one_compaction_recovery_but_not_another() {
    for reject_again in [false, true] {
        let model = Measured::new(
            |request| {
                if is_summary(request) || request.context.summary().is_some() {
                    10
                } else {
                    20
                }
            },
            vec![
                context_limit(),
                completed("handoff"),
                if reject_again {
                    context_limit()
                } else {
                    completed("recovered answer")
                },
            ],
        );
        let (mut runner, mut receiver) = compaction_runner(&model);
        runner.agent = agent_with_budget(100);
        let serve = async {
            let summary = accept_commit(&mut receiver).await;
            assert!(matches!(
                &summary[0].body,
                PartBody::Output(ash_core::ItemBody::Summary {
                    progress: ash_core::ItemSummary::Finished { .. }
                })
            ));
            if !reject_again {
                accept_commit(&mut receiver).await;
            }
        };
        let (result, ()) = tokio::join!(runner.run_loop(), serve);
        if reject_again {
            assert!(
                matches!(result, Err(AshError::Protocol(ProtocolError::ContextLimit { message })) if message.contains("context_length_exceeded"))
            );
        } else {
            assert_eq!(result.unwrap(), TurnResult::Stopped(StopReason::EndTurn));
        }
        let started = model.started.lock().unwrap();
        assert_eq!(started.len(), 3);
        assert!(!is_summary(&started[0]));
        assert!(is_summary(&started[1]));
        assert!(!is_summary(&started[2]));
        assert_eq!(started[2].context.summary(), Some("handoff"));
        assert!(model.attempts.lock().unwrap().is_empty());
        while let Ok(event) = receiver.try_recv() {
            assert!(
                !matches!(event, TestEvent::Commit(_)),
                "no second summary may be confirmed"
            );
        }
    }
}

#[tokio::test]
async fn summary_transport_retries_and_smaller_inputs_share_three_actual_attempts() {
    let model = Measured::new(
        |request| if is_summary(request) { 20 } else { 7000 },
        vec![
            vec![Err(ProtocolError::Request("temporary transport".into()))],
            context_limit(),
            vec![Err(ProtocolError::RateLimited {
                message: "temporary rate limit".into(),
            })],
        ],
    );
    let mut prefix = text_prefix();
    prefix.push(
        Input::user("inspect exact evidence"),
        vec![Arc::new(ModelItem::ToolCall(ToolCall {
            id: ToolCallId::from_provider("large-tool"),
            name: "read".into(),
            arguments: serde_json::json!({"path":"evidence.txt"}),
            result: Ok(ToolOutput::from("x".repeat(30000))),
        }))],
    );
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(8000),
        prefix.clone().with_current(Input::user("current"), vec![]),
    );
    runner.state.compaction = Some(Arc::new(CompactionPlan {
        covered: ash_core::TurnCursor::EndOfTurn {
            turn_id: TurnId::new(),
        },
        execution: false,
        prefix,
    }));
    let original = runner.state.context.clone();
    let (result, committed) = tokio::join!(runner.compact(), accept_commit(&mut receiver));
    assert!(matches!(
        result,
        Err(AshError::Protocol(ProtocolError::RateLimited { .. }))
    ));
    assert!(matches!(
        &committed[0].body,
        PartBody::Output(ash_core::ItemBody::Summary {
            progress: ash_core::ItemSummary::Failed { .. }
        })
    ));
    assert_eq!(runner.state.context, original);
    let started = model.started.lock().unwrap();
    assert_eq!(started.len(), 3);
    assert_eq!(runner.stats.preparations, 3);
    assert_eq!(runner.stats.preparation_failures, 0);
    assert_eq!(runner.stats.request_rejections, 0);
    assert_eq!(runner.stats.capacity_requests, 3);
    assert_eq!(runner.stats.attempts, 3);
    assert_eq!(runner.stats.capacity_timeouts, 0);
    let prompts = started
        .iter()
        .map(|request| request.context.current().unwrap().0.text())
        .collect::<Vec<_>>();
    assert_eq!(
        prompts[0], prompts[1],
        "transport retry must use the same prepared request"
    );
    assert!(
        prompts[2].len() < prompts[1].len(),
        "the context rejection must advance to a smaller input"
    );
    assert!(model.attempts.lock().unwrap().is_empty());
}

#[test]
fn representative_raw_estimate_fixtures_leave_headroom_without_claiming_summary_quality() {
    const BUDGET: usize = 4000;
    let estimate = |context: &ModelContext| {
        ash_core::estimate_request_tokens(
            ModelRequest {
                model: ash_core::ModelId::new("fixture"),
                session_id: None,
                system: context.system().map(str::to_owned),
                context: context.clone(),
                tools: vec![],
                max_tokens: None,
            }
            .view(),
        )
    };
    let mut text = ModelContext::default();
    for _ in 0..10 {
        text.push(
            Input::user("u".repeat(1000)),
            vec![Arc::new(ModelItem::Text("a".repeat(3000)))],
        );
    }
    text = text.with_current(Input::user("recent goal"), vec![]);
    let mut tool = ModelContext::default();
    tool.push(
        Input::user("old evidence"),
        vec![Arc::new(ModelItem::ToolCall(ToolCall {
            id: ToolCallId::from_provider("fixture-call"),
            name: "read".into(),
            arguments: serde_json::json!({"path":"evidence.txt"}),
            result: Ok(ToolOutput::from("result".repeat(5000))),
        }))],
    );
    tool.push(
        Input::user("recent requirement"),
        vec![Arc::new(ModelItem::Text("r".repeat(3000)))],
    );
    tool = tool.with_current(Input::user("current goal"), vec![]);
    let long = ModelContext::default().with_current(
        Input::user("long task goal"),
        (0..3)
            .flat_map(|_| {
                [
                    Arc::new(ModelItem::Text("x".repeat(8000))),
                    Arc::new(ModelItem::ResponseEnd),
                ]
            })
            .collect(),
    );
    for (name, context) in [
        ("text", text),
        ("large_tool", tool),
        ("long_execution", long),
    ] {
        let plan = if name == "long_execution" {
            let count =
                compaction::execution_prefix_len(&context, BUDGET, |tail| Ok(estimate(tail)))
                    .unwrap()
                    .unwrap();
            CompactionPlan::for_execution_prefix(&context, TurnId::new(), ItemId::new(), count)
                .unwrap()
        } else {
            let count = compaction::history_prefix_len(&context, BUDGET, |tail| Ok(estimate(tail)))
                .unwrap();
            assert!(count > 0, "{name} needs a legal old prefix");
            let mut prefix = ModelContext::default();
            for (input, items) in &context.history()[..count] {
                prefix.push(input.as_ref().clone(), items.clone());
            }
            CompactionPlan {
                covered: ash_core::TurnCursor::EndOfTurn {
                    turn_id: TurnId::new(),
                },
                execution: false,
                prefix,
            }
        };
        let before = estimate(&context);
        // Synthetic text measures policy only, not whether an LLM preserves facts.
        let candidate = plan
            .apply(context, "synthetic handoff ".repeat(20))
            .unwrap();
        let after = estimate(&candidate);
        assert_ne!(
            compaction::pressure(before, BUDGET),
            CompactionPressure::None
        );
        compaction::validate_gain(before, after, BUDGET).unwrap();
        assert_eq!(
            compaction::pressure(after, BUDGET),
            CompactionPressure::None
        );
        eprintln!("fixture={name} raw_before={before} raw_after={after} budget={BUDGET} saved={} trigger={} recent={} target={} minimum_gain=10% additional_before_trigger={}", before - after, BUDGET * 80 / 100, BUDGET * 16 / 100, BUDGET * 70 / 100, BUDGET * 80 / 100 - after);
    }
}

#[tokio::test]
async fn encoded_payload_limit_is_independent_of_visual_token_admission() {
    struct OversizedPayload(AtomicUsize);
    impl ModelClient for OversizedPayload {
        fn prepare(&self, _: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
            Ok(PreparedModelRequest::with_estimate(
                RequestEstimate {
                    input_tokens: 1,
                    output_reserve: None,
                    payload_bytes: Some(MAX_OUTPUT_BYTES + 1),
                    version: ash_core::REQUEST_ESTIMATE_VERSION,
                },
                move || {
                    self.0.fetch_add(1, Ordering::SeqCst);
                    Ok(Box::pin(futures::stream::empty()))
                },
            ))
        }
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            unreachable!("prepared payload owns the stream")
        }
    }
    let model = Arc::new(OversizedPayload(AtomicUsize::new(0)));
    let (outcome, parts) = recorded_execution(
        model.clone(),
        ExecutionContext {
            model: ModelContext::default().with_current(Input::user("image"), vec![]),
            compaction: None,
        },
        "unused".into(),
        Arc::new(AtomicUsize::new(0)),
    )
    .await;
    assert_eq!(model.0.load(Ordering::SeqCst), 0);
    assert!(!parts.iter().any(|part| matches!(
        part.body,
        PartBody::Output(
            ash_core::ItemBody::Message { .. }
                | ash_core::ItemBody::Tool { .. }
                | ash_core::ItemBody::ResponseEnd { .. }
        )
    )));
    assert_eq!(
        outcome.result,
        TurnResult::Failed(AppError::PayloadTooLarge.to_string())
    );
}

#[tokio::test]
async fn a_threshold_summary_releases_the_initial_conversation_permit_before_its_own_admission() {
    let model = Measured::new(
        |request| {
            if is_summary(request) {
                20
            } else if request.context.summary().is_some() {
                100
            } else {
                7700
            }
        },
        vec![completed("handoff"), completed("answer")],
    );
    let prefix = text_prefix();
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(8000),
        prefix
            .clone()
            .with_current(Input::user("current task"), vec![]),
    );
    runner.state.compaction = Some(Arc::new(CompactionPlan {
        covered: ash_core::TurnCursor::EndOfTurn {
            turn_id: ash_core::TurnId::new(),
        },
        prefix,
        execution: false,
    }));
    runner.initial_accepted = true;
    runner.initial_permit = Some(runner.acquire_model_permit().await.unwrap());
    assert_eq!(runner.limits.models.available_permits(), 0);
    let serve = async {
        accept_commit(&mut receiver).await;
        accept_commit(&mut receiver).await;
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(runner.run_loop(), serve)
    })
    .await
    .expect("a one-slot summary must not deadlock behind the held conversation permit");
    assert_eq!(result.unwrap(), TurnResult::Stopped(StopReason::EndTurn));
    assert_eq!(runner.stats.attempts, 2);
    assert_eq!(runner.stats.capacity_requests, 3);
    assert!(runner.initial_permit.is_none());
    assert_eq!(runner.limits.models.available_permits(), 1);
    let started = model.started.lock().unwrap();
    assert_eq!(started.len(), 2);
    assert!(is_summary(&started[0]));
    assert!(!is_summary(&started[1]));
}

#[tokio::test]
async fn confirmed_prefix_mode_uses_only_latest_complete_response() {
    let model = Measured::new(|_| 10, vec![]);
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(100),
        ModelContext::default().with_current(Input::user("task"), vec![]),
    );
    runner.events = runner.events.with_confirmed_prefix_compaction();
    assert!(runner.current_compaction(100).unwrap().is_none());
    for text in ["first", "second"] {
        let (result, _) = tokio::join!(
            runner.output(vec![Part::text(text)], false, None),
            accept_commit(&mut receiver)
        );
        result.unwrap();
    }
    let tail = runner.confirmed_tail.unwrap();
    let plan = runner.current_compaction(100).unwrap().unwrap();
    assert_eq!(
        plan.covered,
        ash_core::TurnCursor::ThroughItem {
            turn_id: runner.committer.turn_id,
            item_id: tail,
        }
    );
    assert_eq!(plan.prefix.history().last().unwrap().1.len(), 4);

    runner.confirmed_tail = Some(ItemId::new());
    assert!(runner.current_compaction(100).unwrap().is_none());
    runner.confirmed_tail = Some(tail);
    runner
        .state
        .context
        .append_current([Arc::new(ModelItem::Text("unclosed".into()))])
        .unwrap();
    assert!(runner.current_compaction(100).unwrap().is_none());
}

#[tokio::test]
async fn confirmed_prefix_mode_compacts_under_pressure_before_next_request() {
    let model = Measured::new(
        |request| {
            if is_summary(request) {
                10
            } else if request.context.summary().is_some() {
                20
            } else {
                99
            }
        },
        vec![completed("compressed"), completed("continued")],
    );
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(100),
        ModelContext::default()
            .with_baseline(vec![], String::new())
            .with_current(Input::user("task"), vec![]),
    );
    runner.events = runner
        .events
        .without_automatic_compaction()
        .with_confirmed_prefix_compaction();
    let (result, _) = tokio::join!(
        runner.output(vec![Part::text("confirmed response")], false, None),
        accept_commit(&mut receiver)
    );
    result.unwrap();
    let tail = runner.confirmed_tail.unwrap();
    let serve = async {
        let parts = accept_commit(&mut receiver).await;
        assert!(
            matches!(&parts[0].body, PartBody::Output(ash_core::ItemBody::Summary {
            progress: ash_core::ItemSummary::Finished { covered: ash_core::TurnCursor::ThroughItem { item_id, .. }, .. }
        }) if *item_id == tail)
        );
        accept_commit(&mut receiver).await;
    };
    let (result, ()) = tokio::join!(runner.run_loop(), serve);
    assert_eq!(result.unwrap(), TurnResult::Stopped(StopReason::EndTurn));
    let started = model.started.lock().unwrap();
    assert_eq!(started.len(), 2);
    assert!(is_summary(&started[0]));
    assert_eq!(started[1].context.summary(), Some("compressed"));
}

#[tokio::test]
async fn confirmed_prefix_mode_compacts_before_accepting_reserved_input() {
    let model = Measured::new(
        |request| {
            if is_summary(request) {
                20
            } else if request.context.summary().is_some() {
                100
            } else if request.context.current().unwrap().1.iter().any(|item| {
                matches!(item.as_ref(), ModelItem::Input(input) if input.text() == "PENDING inbox task")
            }) {
                9000
            } else {
                7000
            }
        },
        vec![completed("visual execution handoff")],
    );
    let original = image_input("old visual requirement");
    let mut history = ModelContext::default().with_baseline(vec![], String::new());
    history.push(
        original.clone(),
        vec![Arc::new(ModelItem::Text("history evidence".into()))],
    );
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(8000),
        history.with_current(Input::user("current goal"), vec![]),
    );
    let old = format!("OLD {}", "a".repeat(10000));
    let recent = format!("RECENT {}", "b".repeat(6000));
    let (result, first) = tokio::join!(
        runner.output(vec![Part::text(&old)], false, None),
        accept_commit(&mut receiver)
    );
    result.unwrap();
    let _first_cursor = first
        .iter()
        .find(|part| {
            matches!(
                part.body,
                PartBody::Output(ash_core::ItemBody::ResponseEnd { .. })
            )
        })
        .unwrap()
        .id;
    let (result, _) = tokio::join!(
        runner.output(vec![Part::text(&recent)], false, None),
        accept_commit(&mut receiver)
    );
    result.unwrap();
    let cursor = runner.confirmed_tail.unwrap();
    runner.events = runner
        .events
        .with_inbox()
        .with_confirmed_prefix_compaction();
    let receipt = PartId::new();
    let input_id = ItemId::new();
    let pending = Arc::new(Input::user("PENDING inbox task"));
    let serve = async {
        let EngineEvent::Inbox { reply, .. } = receiver.receiver.recv().await.unwrap() else {
            panic!("expected inbox read");
        };
        assert!(reply
            .send(Ok(Some(InputBatch {
                part_id: receipt,
                inputs: vec![InboxInput {
                    id: input_id,
                    content: pending.clone()
                }],
            })))
            .is_ok());
        let summary = accept_commit(&mut receiver).await;
        assert!(summary
            .iter()
            .all(|part| part.id != receipt && !matches!(part.body, PartBody::Received { .. })));
        let received = accept_commit(&mut receiver).await;
        assert!(received.iter().any(|part| part.id == receipt
            && matches!(&part.body, PartBody::Received { input_ids } if input_ids == &[input_id])));
        summary
    };
    let (result, summary) = tokio::join!(runner.receive(), serve);
    assert!(result.unwrap().is_some());
    assert!(matches!(&summary[0].body,
        PartBody::Output(ash_core::ItemBody::Summary { progress: ash_core::ItemSummary::Finished { covered: ash_core::TurnCursor::ThroughItem { turn_id, item_id }, .. } })
        if *turn_id == runner.committer.turn_id && *item_id == cursor));
    let (_, items) = runner.state.context.current().unwrap();
    assert!(!items
        .iter()
        .any(|item| matches!(item.as_ref(), ModelItem::Text(text) if text == &recent)));
    assert_eq!(
        items
            .iter()
            .filter(|item| matches!(item.as_ref(), ModelItem::Input(input) if input == &pending))
            .count(),
        1
    );
    assert!(!items
        .iter()
        .any(|item| matches!(item.as_ref(), ModelItem::Text(text) if text == &old)));
    assert!(runner.state.context.history().is_empty());
    let started = model.started.lock().unwrap();
    assert_eq!(started.len(), 1);
    assert!(is_summary(&started[0]));
    let summary_input = started[0].context.current().unwrap().0;
    assert!(summary_input.content.contains(&original.content[1]));
    assert!(summary_input.text().contains("OLD "));
    assert!(summary_input.text().contains("history evidence"));
    assert!(summary_input.text().contains("RECENT "));
    assert!(!summary_input.text().contains("PENDING inbox task"));
    assert!(receiver.try_recv().is_err());
}

#[tokio::test]
async fn large_input_wire_allowance_keeps_both_byte_and_token_admission() {
    const INPUT_BYTES: usize = ash_core::MAX_INPUT_BYTES;
    const WIRE_LIMIT: usize = 7 * INPUT_BYTES;
    struct WireModel {
        starts: AtomicUsize,
        tokens: usize,
        overhead: usize,
    }
    impl ModelClient for WireModel {
        fn prepare(
            &self,
            request: ModelRequest,
        ) -> Result<PreparedModelRequest<'_>, ProtocolError> {
            let input = request.context.current().unwrap().0;
            let [Content::Text(text)] = input.content.as_slice() else {
                panic!("expected text");
            };
            let mut wire = ash_core::ByteCount(0);
            serde_json::to_writer(&mut wire, text).unwrap();
            assert_eq!(wire.0, 6 * INPUT_BYTES + 2);
            Ok(PreparedModelRequest::with_estimate(
                RequestEstimate {
                    input_tokens: self.tokens,
                    output_reserve: None,
                    payload_bytes: Some(wire.0 + self.overhead),
                    version: ash_core::REQUEST_ESTIMATE_VERSION,
                },
                move || {
                    self.starts.fetch_add(1, Ordering::SeqCst);
                    Ok(Box::pin(futures::stream::iter(completed("done"))))
                },
            ))
        }
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            unreachable!("prepared payload owns the stream")
        }
    }
    for (tokens, overhead, should_start) in
        [(10, 128, true), (200, 128, false), (10, INPUT_BYTES, false)]
    {
        let model = Arc::new(WireModel {
            starts: AtomicUsize::new(0),
            tokens,
            overhead,
        });
        let (sender, mut receiver) = test_channel(64);
        let turn = TurnId::new();
        let task = tokio::spawn(run_with_failure(
            model.clone(),
            agent_with_budget(100),
            ExecutionContext {
                model: ModelContext::default()
                    .with_current(Input::user("\u{0001}".repeat(INPUT_BYTES)), vec![]),
                compaction: None,
            },
            Execution {
                session_id: SessionId::new(),
                kind: MessageKind::Normal,
                events: Events::new(turn, "test".into(), sender.clone())
                    .with_request_byte_limits(3 * INPUT_BYTES, WIRE_LIMIT),
                committer: Committer::new(turn, sender),
                cancellation: CancellationToken::new(),
                limits: Limits {
                    models: Arc::new(Semaphore::new(1)),
                    tools: Arc::new(Semaphore::new(1)),
                },
            },
        ));
        let mut parts = ConfirmedParts::default();
        while let Some(event) = receiver.recv().await {
            if let TestEvent::Commit(request) = event {
                parts.confirm(request);
            }
        }
        let report = task.await.unwrap();
        assert_eq!(
            model.starts.load(Ordering::SeqCst),
            usize::from(should_start),
            "tokens={tokens}, overhead={overhead}, error={:?}",
            report.error
        );
        if should_start {
            assert!(report.error.is_none());
        } else if tokens > 100 {
            assert!(matches!(report.error, Some(AshError::Config(_))));
        } else {
            assert!(matches!(
                report.error,
                Some(AshError::App(AppError::PayloadTooLarge))
            ));
        }
    }
}
