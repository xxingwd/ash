use super::*;
use ash_core::{Content, Item, ToolCall, ToolCallId};

type Attempt = Vec<Result<ModelEvent, ProtocolError>>;

/// A deterministic final-request estimator and actual-attempt recorder. No LLM
/// output or quality claim is inferred from these synthetic budget fixtures.
struct Measured {
    estimate: Box<dyn Fn(&ModelRequest) -> usize + Send + Sync>,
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
            attempts: Mutex::new(attempts.into()),
            prepared: Mutex::new(Vec::new()),
            started: Mutex::new(Vec::new()),
        }
    }
}

fn is_summary(request: &ModelRequest) -> bool {
    request.system.as_deref() == Some(compaction::SYSTEM_PROMPT)
}

impl ModelClient for Measured {
    fn prepare(&self, request: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
        let input_tokens = (self.estimate)(&request);
        self.prepared.lock().unwrap().push(request.clone());
        Ok(PreparedModelRequest::with_estimate(
            RequestEstimate {
                input_tokens,
                output_reserve: None,
                payload_bytes: None,
                version: ash_core::REQUEST_ESTIMATE_VERSION,
            },
            move || self.stream(request.clone()),
        )
        .with_budget_key("deterministic-budget-fixture".into()))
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
        vec![Arc::new(Item::Text("old evidence".into()))],
    );
    prefix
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

#[tokio::test]
async fn overflowing_current_images_do_not_displace_a_safe_history_text_plan() {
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
    let current = Input {
        content: vec![
            Content::Text("inspect this original image".into()),
            Content::Image {
                media_type: "image/png".into(),
                data: vec![1, 2, 3].into(),
            },
        ],
    };
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent_with_budget(100),
        prefix.clone().with_current(
            current.clone(),
            vec![Arc::new(Item::Text("confirmed".into()))],
        ),
    );
    runner.confirmed_tail = Some(PartId::new());
    let covered = MessageId::new();
    runner.state.compaction = Some(Arc::new(CompactionPlan {
        covered_through: covered,
        covered_part: None,
        prefix,
    }));
    let serve = async {
        let summary = accept_commit(&mut receiver).await;
        accept_commit(&mut receiver).await;
        summary
    };
    let (result, summary) = tokio::join!(runner.run_loop(), serve);
    assert_eq!(result.unwrap(), MessageResult::Stopped(StopReason::EndTurn));
    assert!(matches!(&summary[0].body,
        PartBody::Summary { progress: SummaryProgress::Finished { covered_through, covered_part: None, .. } }
        if *covered_through == covered));
    let started = model.started.lock().unwrap();
    assert_eq!(started.len(), 2);
    assert!(is_summary(&started[0]));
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
        vec![Arc::new(Item::ToolCall(ToolCall {
            id: ToolCallId::from_provider("large-result"),
            name: "read".into(),
            arguments: serde_json::json!({"path":"evidence.txt"}),
            result: Ok(ToolOutput::from("x".repeat(1500))),
        }))],
    );
    let plan = CompactionPlan {
        covered_through: MessageId::new(),
        covered_part: None,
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
async fn oversized_pending_batch_is_not_consumed_or_compacted_repeatedly() {
    let model = Measured::new(
        |request| {
            if is_summary(request) {
                return 20;
            }
            if request.context.current().unwrap().1.iter().any(|item| {
                matches!(item.as_ref(), Item::Input(input) if input.text() == "PENDING oversized batch")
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
                vec![Arc::new(Item::Text("confirmed evidence".into()))],
            ),
    );
    runner.confirmed_tail = Some(PartId::new());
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
                    id: MessageId::new(),
                    content: input.clone()
                }],
            })))
            .is_ok());
        accept_commit(&mut receiver).await
    };
    let (result, committed) = tokio::join!(runner.receive(), serve);
    assert!(matches!(
        result,
        Err(AshError::App(AppError::PayloadTooLarge))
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
        .any(|item| matches!(item.as_ref(), Item::Input(_))));
    assert_eq!(input.text(), "PENDING oversized batch");
    assert_eq!(model.started.lock().unwrap().len(), 1);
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
        .find(|part| matches!(part.body, PartBody::ResponseEnd { .. }))
        .unwrap()
        .id;
    let (result, _) = tokio::join!(
        runner.output(vec![Part::text(&recent)], false, None),
        accept_commit(&mut receiver)
    );
    result.unwrap();
    let plan = runner.current_compaction(8000).unwrap().unwrap();
    assert_eq!(plan.covered_part, Some(cursor));
    assert_eq!(plan.covered_through, runner.committer.message_id);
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
        matches!(&summary[0].body, PartBody::Summary { progress: SummaryProgress::Finished { covered_part: Some(id), .. } } if *id == cursor)
    );
    let (_, items) = runner.state.context.current().unwrap();
    let texts = items
        .iter()
        .filter_map(|item| match item.as_ref() {
            Item::Text(text) => Some(text.as_str()),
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
        matches!(committed.as_slice(), [Part { body: PartBody::Summary { progress: SummaryProgress::Failed { error, .. } }, .. }] if error.contains("insufficient compaction gain"))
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
                            PartBody::ResponseEnd { budget } => budget.as_ref(),
                            _ => None,
                        })
                        .unwrap();
                    assert_eq!(checkpoint.observed_input, 7);
                    assert_eq!(checkpoint.estimated_input, 20);
                    assert!(!commit.parts.iter().any(|part| matches!(&part.body, PartBody::Text { text } if text.contains("discarded"))));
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
            assert_eq!(result.unwrap(), MessageResult::Stopped(StopReason::EndTurn));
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
                PartBody::Summary {
                    progress: SummaryProgress::Finished { .. }
                }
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
            assert_eq!(result.unwrap(), MessageResult::Stopped(StopReason::EndTurn));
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
        vec![Arc::new(Item::ToolCall(ToolCall {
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
        covered_through: MessageId::new(),
        covered_part: None,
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
        PartBody::Summary {
            progress: SummaryProgress::Failed { .. }
        }
    ));
    assert_eq!(runner.state.context, original);
    let started = model.started.lock().unwrap();
    assert_eq!(started.len(), 3);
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
            vec![Arc::new(Item::Text("a".repeat(3000)))],
        );
    }
    text = text.with_current(Input::user("recent goal"), vec![]);
    let mut tool = ModelContext::default();
    tool.push(
        Input::user("old evidence"),
        vec![Arc::new(Item::ToolCall(ToolCall {
            id: ToolCallId::from_provider("fixture-call"),
            name: "read".into(),
            arguments: serde_json::json!({"path":"evidence.txt"}),
            result: Ok(ToolOutput::from("result".repeat(5000))),
        }))],
    );
    tool.push(
        Input::user("recent requirement"),
        vec![Arc::new(Item::Text("r".repeat(3000)))],
    );
    tool = tool.with_current(Input::user("current goal"), vec![]);
    let long = ModelContext::default().with_current(
        Input::user("long task goal"),
        (0..3)
            .flat_map(|_| {
                [
                    Arc::new(Item::Text("x".repeat(8000))),
                    Arc::new(Item::ResponseEnd),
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
            CompactionPlan::for_execution_prefix(&context, MessageId::new(), PartId::new(), count)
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
                covered_through: MessageId::new(),
                covered_part: None,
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
        PartBody::Text { .. } | PartBody::Tool { .. } | PartBody::ResponseEnd { .. }
    )));
    assert_eq!(
        outcome.result,
        MessageResult::Failed(AppError::PayloadTooLarge.to_string())
    );
}
