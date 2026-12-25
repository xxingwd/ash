use crate::compaction::SYSTEM_PROMPT as COMPACTION_SYSTEM_PROMPT;
use ash_core::Input;
use tokio::sync::mpsc;

fn test_estimate(input_tokens: usize) -> RequestEstimate {
    RequestEstimate {
        input_tokens,
        output_reserve: None,
        payload_bytes: None,
        version: ash_core::REQUEST_ESTIMATE_VERSION,
    }
}

mod attempts;
mod budget;
mod code_mode;
mod definition;
mod handoff;
mod manual_compaction;

enum TestEvent {
    Tail { parts: Vec<Part>, usage: Usage },
    Tool,
    Commit(TestCommit),
}
struct TestCommit {
    parts: Vec<Part>,
    usage: Usage,
    reply: oneshot::Sender<Result<Arc<[Part]>, AshError>>,
}
#[derive(Default)]
struct ConfirmedParts {
    parts: Vec<Part>,
    usage: Usage,
}
impl ConfirmedParts {
    fn confirm(&mut self, request: TestCommit) {
        assert!(request.usage.covers(self.usage));
        let mut ids: HashSet<_> = self.parts.iter().map(|part| part.id).collect();
        for part in &request.parts {
            assert!(part.is_confirmable(), "unconfirmable part: {part:?}");
            assert!(ids.insert(part.id), "duplicate part: {}", part.id);
        }
        self.parts.extend(request.parts.iter().cloned());
        self.usage = request.usage;
        request.reply.send(Ok(request.parts.into())).unwrap();
    }
}
struct TestReceiver {
    receiver: Receiver,
    parts: Vec<Part>,
    staged: Option<Arc<[Part]>>,
}
fn test_channel(capacity: usize) -> (Sender, TestReceiver) {
    let (sender, receiver) = channel(capacity);
    (
        sender,
        TestReceiver {
            receiver,
            parts: Vec::new(),
            staged: None,
        },
    )
}
impl TestReceiver {
    fn handle(&mut self, event: EngineEvent) -> Option<TestEvent> {
        match event {
            EngineEvent::Retry { .. } => panic!("standalone runner does not report retries"),
            EngineEvent::AcceptInput { reply, .. } => {
                let _ = reply.send(Ok(()));
                None
            }
            EngineEvent::Script { .. }
            | EngineEvent::Inbox { .. }
            | EngineEvent::CloseInbox { .. } => {
                panic!("standalone runner has no inbox")
            }
            EngineEvent::Stage { parts, .. } => {
                self.staged = Some(parts);
                None
            }
            EngineEvent::Inspect { reply, .. } => {
                let _ = reply.send(Ok(self.parts.clone()));
                None
            }
            EngineEvent::Commit(request) => {
                let parts = self
                    .staged
                    .take()
                    .expect("stage precedes identity confirmation");
                assert!(parts.iter().map(|part| part.id).eq(request.part_ids));
                self.parts.clear();
                Some(TestEvent::Commit(TestCommit {
                    parts: parts.to_vec(),
                    usage: request.usage,
                    reply: request.reply,
                }))
            }
            EngineEvent::Tool { part, .. } => {
                self.put(*part);
                Some(TestEvent::Tool)
            }
            EngineEvent::Change { changes, usage, .. } => {
                for change in changes {
                    match change {
                        PartChange::Clear => self.parts.clear(),
                        PartChange::Put(part) => self.put(*part),
                        PartChange::Append { part_id, text } => self
                            .parts
                            .iter_mut()
                            .find(|part| part.id == part_id)
                            .unwrap()
                            .body
                            .stream_text_mut()
                            .unwrap()
                            .push_str(&text),
                        PartChange::FinishReasoning {
                            part_id,
                            elapsed_seconds,
                        } => match &mut self
                            .parts
                            .iter_mut()
                            .find(|part| part.id == part_id)
                            .unwrap()
                            .body
                        {
                            PartBody::Output(ash_core::ItemBody::Reasoning {
                                elapsed_seconds: elapsed,
                                ..
                            }) => *elapsed = elapsed_seconds,
                            _ => panic!("invalid reasoning completion"),
                        },
                    }
                }
                Some(TestEvent::Tail {
                    parts: self.parts.clone(),
                    usage,
                })
            }
        }
    }
    fn put(&mut self, part: Part) {
        if let Some(old) = self.parts.iter_mut().find(|old| old.id == part.id) {
            *old = part;
        } else {
            self.parts.push(part);
        }
    }
    async fn recv(&mut self) -> Option<TestEvent> {
        loop {
            let event = self.receiver.recv().await?;
            if let Some(event) = self.handle(event) {
                return Some(event);
            }
        }
    }
    fn try_recv(&mut self) -> Result<TestEvent, mpsc::error::TryRecvError> {
        loop {
            let event = self.receiver.try_recv()?;
            if let Some(event) = self.handle(event) {
                return Ok(event);
            }
        }
    }
}

use super::*;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
};

#[test]
fn retains_plain_text_and_error_head_tail_truncation() {
    let text = format!("head{}tail", "x".repeat(100 * 1024));
    let head_bytes =
        MAX_AGENT_OUTPUT_BYTES - AGENT_OUTPUT_TRUNCATION_NOTICE.len() - AGENT_OUTPUT_TAIL_BYTES;
    let expected = format!(
        "head{}{AGENT_OUTPUT_TRUNCATION_NOTICE}{}tail",
        "x".repeat(head_bytes - 4),
        "x".repeat(AGENT_OUTPUT_TAIL_BYTES - 4)
    );
    assert_eq!(
        limit_tool_result(Ok(ToolOutput::from(text.clone())))
            .unwrap()
            .text,
        expected
    );
    let error = limit_tool_result(Err(ToolError::Execution(text.clone()))).unwrap_err();
    assert!(matches!(error, ToolError::Execution(output) if output == expected));
    let error = limit_tool_result(Err(ToolError::CommandFailed {
        status: "7".into(),
        output: text,
    }))
    .unwrap_err();
    assert!(matches!(error, ToolError::CommandFailed { status, output }
        if status == "7" && output == expected));
}

#[test]
fn limits_text_after_images_without_losing_the_image() {
    for bytes in [100 * 1024, 9 * 1024 * 1024] {
        let image = ash_core::Content::Image {
            media_type: "image/png".into(),
            data: vec![1, 2, 3].into(),
        };
        let text = format!("head{}tail", "x".repeat(bytes));
        let expected = limit_tool_result(Ok(ToolOutput::from(text.clone())))
            .unwrap()
            .text;
        let output = limit_tool_result(Ok(ToolOutput::with_attachments(
            "",
            vec![image.clone(), ash_core::Content::Text(text)],
        )))
        .unwrap();
        assert_eq!(
            output.attachments,
            vec![image, ash_core::Content::Text(expected)]
        );
    }
}

#[test]
fn shares_head_and_tail_budget_across_text_blocks_in_original_order() {
    let image = ash_core::Content::Image {
        media_type: "image/png".into(),
        data: vec![1, 2, 3].into(),
    };
    let head = "a".repeat(40 * 1024);
    let output = limit_tool_result(Ok(ToolOutput::with_attachments(
        head.clone(),
        vec![
            image.clone(),
            ash_core::Content::Text("b".repeat(20 * 1024)),
            image.clone(),
            ash_core::Content::Text("c".repeat(30 * 1024)),
            ash_core::Content::Text("d".repeat(30 * 1024)),
        ],
    )))
    .unwrap();
    let remaining_head = MAX_AGENT_OUTPUT_BYTES
        - AGENT_OUTPUT_TRUNCATION_NOTICE.len()
        - AGENT_OUTPUT_TAIL_BYTES
        - head.len();
    assert_eq!(output.text, head);
    assert_eq!(
        output.attachments,
        vec![
            image.clone(),
            ash_core::Content::Text(format!(
                "{}{AGENT_OUTPUT_TRUNCATION_NOTICE}",
                "b".repeat(remaining_head)
            )),
            image,
            ash_core::Content::Text(String::new()),
            ash_core::Content::Text("d".repeat(AGENT_OUTPUT_TAIL_BYTES)),
        ]
    );
    assert_eq!(
        output
            .model_input()
            .content
            .iter()
            .filter_map(|block| match block {
                ash_core::Content::Text(text) => Some(text.len()),
                ash_core::Content::Image { .. } => None,
            })
            .sum::<usize>(),
        MAX_AGENT_OUTPUT_BYTES
    );
}

#[test]
fn preserves_small_text_blocks_and_images() {
    let output = ToolOutput::with_attachments(
        "before",
        vec![
            ash_core::Content::Image {
                media_type: "image/png".into(),
                data: vec![1, 2, 3].into(),
            },
            ash_core::Content::Text("after".into()),
        ],
    );
    assert_eq!(limit_tool_result(Ok(output.clone())).unwrap(), output);
}

#[test]
fn aligns_shared_head_and_tail_boundaries_to_utf8() {
    let output = limit_tool_result(Ok(ToolOutput::with_attachments(
        "🦀".repeat(15 * 1024),
        vec![ash_core::Content::Text("尾".repeat(10 * 1024))],
    )))
    .unwrap();
    let text = output.model_input().into_text();
    // Input's separator is not part of the tool's text budget.
    assert!(
        output.text.len()
            + match &output.attachments[0] {
                ash_core::Content::Text(text) => text.len(),
                _ => unreachable!(),
            }
            <= MAX_AGENT_OUTPUT_BYTES
    );
    assert_eq!(text.matches(AGENT_OUTPUT_TRUNCATION_NOTICE).count(), 1);
    assert!(text.starts_with("🦀"));
    assert!(text.ends_with("尾"));
}

#[tokio::test]
async fn publishes_thought_elapsed_before_completion() {
    let (sender, mut receiver) = test_channel(4);
    let events = Events::new(TurnId::new(), "test/model".into(), sender);
    let capabilities = Capabilities::new(&Agent::new(ash_core::ModelId::new("test"), vec![]));
    let mut response = ResponseAccumulator::new(&capabilities);
    response
        .update(
            Some(&events),
            ModelEvent::Reasoning("first".into()),
            Usage::default(),
        )
        .await
        .unwrap();
    receiver.recv().await.unwrap();
    response.thought_started_at = Some(Instant::now() - Duration::from_secs(2));
    response
        .update(
            Some(&events),
            ModelEvent::Reasoning(" second".into()),
            Usage::default(),
        )
        .await
        .unwrap();
    let TestEvent::Tail { parts, .. } = receiver.recv().await.unwrap() else {
        panic!("expected streamed parts");
    };
    assert!(
        matches!(&parts[0].body, PartBody::Output(ash_core::ItemBody::Reasoning { text, .. }) if text == "first second")
    );
    assert!(response.thought_started_at.is_some());
}

#[tokio::test]
async fn freezes_thought_elapsed_when_text_starts() {
    let capabilities = Capabilities::new(&Agent::new(ash_core::ModelId::new("test"), vec![]));
    let mut response = ResponseAccumulator::new(&capabilities);
    response
        .update(
            None,
            ModelEvent::Reasoning("thought".into()),
            Usage::default(),
        )
        .await
        .unwrap();
    response.thought_started_at = Some(Instant::now() - Duration::from_secs(3));
    response
        .update(None, ModelEvent::Text("answer".into()), Usage::default())
        .await
        .unwrap();
    let thought = response.content[0].clone();
    response
        .update(
            None,
            ModelEvent::Usage(ModelUsage {
                input_tokens: Some(0),
                output_tokens: Some(0),
                complete: true,
                ..Default::default()
            }),
            Usage::default(),
        )
        .await
        .unwrap();
    assert_eq!(response.content[0], thought);
    assert!(response.thought_started_at.is_none());
    assert!(
        matches!(thought.body, PartBody::Output(ash_core::ItemBody::Reasoning { elapsed_seconds, .. }) if elapsed_seconds >= 3)
    );
}

#[tokio::test]
async fn starts_thought_timer_after_private_continuation() {
    let capabilities = Capabilities::new(&Agent::new(ash_core::ModelId::new("test"), vec![]));
    let mut response = ResponseAccumulator::new(&capabilities);
    response
        .update(
            None,
            ModelEvent::Continuation(ash_core::Continuation {
                tools_hash: None,
                protocol: "test".into(),
                model: "model".into(),
                data: serde_json::json!({"private": "opaque"}),
            }),
            Usage::default(),
        )
        .await
        .unwrap();
    response
        .update(
            None,
            ModelEvent::Reasoning("visible".into()),
            Usage::default(),
        )
        .await
        .unwrap();
    assert_eq!(response.content.len(), 2);
    assert!(response.content[0].provider.is_some());
    assert!(response.content[1].provider.is_none());
    assert!(response.thought_started_at.is_some());
}

#[tokio::test]
async fn publishes_tool_names_and_parameter_previews_together() {
    let tool = ash_core::define_tool_with_options(
        "read",
        "read a file",
        ash_core::ToolOptions {
            preview: |input| ash_core::ToolPreview {
                description: input["path"].as_str().unwrap().into(),
                resource: Some(ash_core::ToolResource::File {
                    path: input["path"].as_str().unwrap().into(),
                    line: None,
                    limit: None,
                    read: true,
                }),
                ..Default::default()
            },
            ..Default::default()
        },
        |_, _: serde_json::Value| async { Ok::<_, ToolError>("unused") },
    )
    .unwrap();
    let capabilities = Capabilities::new(&Agent::new(ash_core::ModelId::new("test"), vec![tool]));
    let (sender, mut receiver) = channel(8);
    let events = Events::new(TurnId::new(), "test".into(), sender);
    let mut response = ResponseAccumulator::new(&capabilities);
    let long_path = "x".repeat(5000);
    for (name, path) in [
        ("read", "a.rs"),
        ("read", "b.rs"),
        ("remote", "c.rs"),
        ("read", long_path.as_str()),
    ] {
        let input = serde_json::json!({"path": path});
        let arguments = input.to_string();
        response
            .update(
                Some(&events),
                ModelEvent::ToolCall {
                    id: ash_core::ToolCallId::new(),
                    name: name.into(),
                    arguments: arguments.clone(),
                },
                Usage::default(),
            )
            .await
            .unwrap();
        let EngineEvent::Change { changes, .. } = receiver.try_recv().unwrap() else {
            panic!("expected a tool publication before the response ends");
        };
        let [PartChange::Put(part)] = changes.as_slice() else {
            panic!("the whole tool must be published in one change");
        };
        let PartBody::Output(ash_core::ItemBody::Tool {
            name: published_name,
            preview,
            progress: ToolProgress::Preparing { input_text },
            ..
        }) = &part.body
        else {
            panic!("expected a tool waiting for execution");
        };
        let expected = if name == "read" {
            capabilities
                .selected_tools()
                .next()
                .unwrap()
                .preview(&input)
        } else {
            ash_core::ToolPreview::generic(&input)
        };
        assert_eq!(published_name, name);
        assert_eq!(input_text, &arguments);
        assert_eq!(preview.as_ref(), &expected.bounded());
        assert!(receiver.try_recv().is_err());
    }
}

#[tokio::test]
async fn applies_model_events_without_publication() {
    let capabilities = Capabilities::new(&Agent::new(ash_core::ModelId::new("test"), vec![]));
    let mut response = ResponseAccumulator::new(&capabilities);
    let call_id = ash_core::ToolCallId::new();
    for event in [
        ModelEvent::Reasoning("first".into()),
        ModelEvent::Reasoning(" thought".into()),
        ModelEvent::Text("an".into()),
        ModelEvent::Text(" answer".into()),
        ModelEvent::ToolCall {
            id: call_id.clone(),
            name: "effect".into(),
            arguments: "{\"value\":1}".into(),
        },
        ModelEvent::Continuation(ash_core::Continuation {
            protocol: "test".into(),
            model: "model".into(),
            data: serde_json::json!({"private": "opaque"}),
            tools_hash: None,
        }),
        ModelEvent::Usage(ModelUsage {
            input_tokens: Some(12),
            output_tokens: Some(7),
            complete: true,
            ..Default::default()
        }),
        ModelEvent::Usage(ModelUsage {
            input_tokens: Some(5),
            output_tokens: Some(9),
            complete: true,
            ..Default::default()
        }),
        ModelEvent::Stop(StopReason::EndTurn),
    ] {
        response
            .update(None, event, Usage::default())
            .await
            .unwrap();
    }
    assert_eq!(response.content.len(), 4);
    assert!(matches!(&response.content[0].body,
        PartBody::Output(ash_core::ItemBody::Reasoning { text, .. }) if text == "first thought"));
    assert_eq!(response.content[1].body.text(), Some("an answer"));
    assert!(matches!(&response.content[2].body,
        PartBody::Output(ash_core::ItemBody::Tool { call_id: id, name, preview, progress: ToolProgress::Preparing { input_text } })
        if id == &call_id && name == "effect" && input_text == "{\"value\":1}" && preview.description == "value: 1"));
    assert_eq!(
        response.content[3].provider,
        Some(ProviderData {
            route: "".into(),
            protocol: "test".into(),
            model: "model".into(),
            data: serde_json::json!({"private": "opaque"}),
            tools_hash: None,
        })
    );
    assert_eq!(response.stats().input_tokens, 5);
    assert_eq!(response.stats().output_tokens, 9);
    assert!(response.thought_started_at.is_none());
}

#[derive(Default)]
struct Scripted {
    responses: Mutex<VecDeque<Vec<ModelEvent>>>,
    requests: Mutex<Vec<ModelRequest>>,
    compact_after_output: bool,
}
impl ModelClient for Scripted {
    fn prepare(&self, request: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
        let tokens = if request.context.summary().is_some() {
            10
        } else if self.compact_after_output
            && request.context.summary().is_none()
            && request
                .context
                .current()
                .is_some_and(|(_, items)| !items.is_empty())
        {
            97
        } else {
            20
        };
        Ok(PreparedModelRequest::with_estimate(
            test_estimate(tokens),
            move || self.stream(request.clone()),
        ))
    }
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.requests.lock().unwrap().push(request);
        let mut events = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected model call");
        events.push(ModelEvent::Stop(StopReason::EndTurn));
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
}
fn confirmation_runner(
    model: &dyn ModelClient,
    agent: Agent,
    context: ModelContext,
) -> (Runner<'_>, TestReceiver) {
    let (sender, receiver) = test_channel(8);
    let id = TurnId::new();
    let state = State {
        context_byte_limit: MAX_OUTPUT_BYTES,
        capabilities: Capabilities::new(&agent),
        context,
        compaction: None,
    };
    (
        Runner {
            background: Default::default(),
            initial_accepted: false,
            initial_permit: None,
            confirmed_tail: None,
            response_boundaries: Vec::new(),
            last_prompt: None,
            model,
            agent,
            state,
            session_id: SessionId::new(),
            committer: Committer::new(id, sender.clone()),
            events: Events::new(id, "test".into(), sender),
            cancellation: CancellationToken::new(),
            limits: Limits {
                models: Arc::new(Semaphore::new(1)),
            },
            usage: Usage::default(),
            stats: ModelCallStats::default(),
        },
        receiver,
    )
}

#[tokio::test]
async fn confirmed_receipt_tail_uses_the_last_input_item_and_rejection_keeps_the_tail() {
    let model = Scripted::default();
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        Agent::new(ash_core::ModelId::new("test"), vec![]),
        ModelContext::default().with_current(Input::user("task"), vec![]),
    );
    let first = ItemId::new();
    let last = ItemId::new();
    let receipt = Part {
        parent_tool_id: None,
        id: PartId::new(),
        body: PartBody::Received {
            input_ids: vec![first, last],
        },
        provider: None,
    };
    let marker = receipt.id;
    let transition = ValidatedTransition {
        parts: vec![receipt],
        next: runner.state.clone(),
    };
    let serve = async {
        let Some(TestEvent::Commit(request)) = receiver.recv().await else {
            panic!("expected commit")
        };
        request.reply.send(Ok(request.parts.into())).unwrap();
    };
    let (result, ()) = tokio::join!(runner.confirm(transition), serve);
    result.unwrap();
    let expected = last;
    assert_ne!(expected, ItemId::from(uuid::Uuid::from(marker)));
    assert_eq!(runner.confirmed_tail, Some(expected));

    let transition = ValidatedTransition {
        parts: vec![Part::text("rejected")],
        next: runner.state.clone(),
    };
    let serve = async {
        let Some(TestEvent::Commit(request)) = receiver.recv().await else {
            panic!("expected commit")
        };
        request.reply.send(Err(AppError::Conflict.into())).unwrap();
    };
    let (result, ()) = tokio::join!(runner.confirm(transition), serve);
    assert!(result.is_err());
    assert_eq!(runner.confirmed_tail, Some(expected));
}

#[tokio::test]
async fn final_response_closes_the_inbox_without_requesting_unread_reports() {
    let model = Scripted {
        responses: Mutex::new(VecDeque::from([vec![ModelEvent::Text(
            "final reply".into(),
        )]])),
        ..Default::default()
    };
    let context = ModelContext::default().with_current(Input::from("task"), vec![]);
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        Agent::new(ash_core::ModelId::new("test"), vec![]),
        context,
    );
    runner.events = runner.events.with_inbox();
    let serve = async {
        let mut reads = 0;
        loop {
            let event = receiver.receiver.recv().await.unwrap();
            match event {
                EngineEvent::Inbox { reply, .. } => {
                    reads += 1;
                    assert_eq!(reads, 1, "a final response must not poll for late reports");
                    assert!(reply.send(Ok(None)).is_ok());
                }
                EngineEvent::CloseInbox { reply, .. } => {
                    assert_eq!(reads, 1);
                    reply.send(Ok(())).unwrap();
                    break;
                }
                event => {
                    if let Some(TestEvent::Commit(request)) = receiver.handle(event) {
                        request.reply.send(Ok(request.parts.into())).unwrap();
                    }
                }
            }
        }
    };
    let (result, ()) = tokio::join!(runner.run_loop(), serve);
    assert_eq!(result.unwrap(), TurnResult::Stopped(StopReason::EndTurn));
    assert_eq!(model.requests.lock().unwrap().len(), 1);
}

fn skill_result(tools: Vec<String>) -> Part {
    Part::new(ash_core::ItemBody::Tool {
        preview: Default::default(),
        call_id: ash_core::ToolCallId::new(),
        // Effects have meaning independently of a tool's name or argument shape.
        name: "custom_loader".into(),
        progress: ToolProgress::Finished {
            input: serde_json::json!({"unrelated": true}),
            result: Ok(ToolOutput {
                effects: vec![ash_core::ToolEffect::SkillLoaded {
                    name: "review".into(),
                    tools,
                }],
                ..ToolOutput::from("loaded")
            }),
        },
    })
}

fn restricted_agent() -> Agent {
    Agent::new(
        ash_core::ModelId::new("test"),
        vec![
            ash_core::define_tool("edit", "edit", |_, (): ()| async { Ok("edited") }).unwrap(),
            ash_core::define_tool("read", "read", |_, (): ()| async { Ok("read") }).unwrap(),
        ],
    )
    .configure(&crate::AgentConfig::new(
        ash_core::ModelId::new("test"),
        Some(
            crate::Profile::parse(
                "editor",
                "---\ndescription: Editor\ntools: edit\n---\nEdit files",
            )
            .unwrap(),
        ),
        None,
    ))
    .unwrap()
}

#[tokio::test]
async fn rejected_commit_preserves_context_and_capabilities() {
    let agent = restricted_agent();
    let model = Scripted::default();
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent,
        ModelContext::default().with_current(Input::user("input"), vec![]),
    );
    let original = runner.state.context.clone();
    let next = runner.state.clone();
    let reject = async {
        let TestEvent::Commit(request) = receiver.recv().await.unwrap() else {
            panic!("expected commit")
        };
        request
            .reply
            .send(Err(AppError::StorageUnavailable.into()))
            .unwrap();
    };
    let transition = next
        .transition(
            &runner.agent,
            &runner.events.route,
            vec![skill_result(vec!["edit".into()])],
        )
        .unwrap();
    let (result, ()) = tokio::join!(runner.confirm(transition), reject);
    assert!(result.is_err());
    assert_eq!(runner.state.context, original);
    let records = changed_skill_catalog();
    let catalog = ash_core::EffectiveContext::from_iter(&records);
    runner
        .state
        .capabilities
        .refresh(&runner.agent, vec![], &catalog)
        .unwrap();
}

#[tokio::test]
async fn invalid_candidates_never_reach_the_committer() {
    let cases = [
        (ModelContext::default(), Part::text("missing current input")),
        (
            ModelContext::default()
                .with_current(Input::user("x".repeat(MAX_OUTPUT_BYTES / 2)), vec![]),
            Part::text("y".repeat(MAX_OUTPUT_BYTES / 2 + 1)),
        ),
        (
            ModelContext::default().with_current(Input::user("input"), vec![]),
            skill_result(vec!["missing".into()]),
        ),
    ];
    for (context, part) in cases {
        let model = Scripted::default();
        let (runner, mut receiver) =
            confirmation_runner(&model, restricted_agent(), context.clone());
        let next = runner.state.clone();
        let result = next.transition(&runner.agent, &runner.events.route, vec![part]);
        assert!(result.is_err());
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert_eq!(runner.state.context, context);
        assert_eq!(
            runner
                .state
                .capabilities
                .selected_tools()
                .next()
                .unwrap()
                .name(),
            "edit"
        );
    }
}

fn changed_skill_catalog() -> [ash_core::ContextRecord; 1] {
    [ash_core::ContextRecord::new(
        ash_core::ContextUpdate::SkillCatalog {
            entries: vec![ash_core::SkillEntry {
                name: "review".into(),
                description: "review".into(),
                tools: vec!["read".into()],
            }],
        },
    )]
}

#[tokio::test]
async fn confirmed_typed_skill_effects_are_revalidated_only_in_the_current_execution() {
    let agent = restricted_agent();
    let model = Scripted::default();
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        agent.clone(),
        ModelContext::default().with_current(Input::user("input"), vec![]),
    );
    let next = runner.state.clone();
    let accept = async {
        let TestEvent::Commit(request) = receiver.recv().await.unwrap() else {
            panic!("expected commit")
        };

        request
            .reply
            .send(Ok(request.parts.clone().into()))
            .unwrap();
    };
    let transition = next
        .transition(
            &runner.agent,
            &runner.events.route,
            vec![skill_result(vec!["edit".into()])],
        )
        .unwrap();
    let (result, ()) = tokio::join!(runner.confirm(transition), accept);
    result.unwrap();
    assert_eq!(
        runner
            .state
            .capabilities
            .selected_tools()
            .next()
            .unwrap()
            .name(),
        "edit"
    );
    let records = changed_skill_catalog();
    let catalog = ash_core::EffectiveContext::from_iter(&records);
    let error = runner
        .state
        .capabilities
        .refresh(&agent, vec![], &catalog)
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("does not allow skill to enable tool: read"));
    let mut another_execution = Capabilities::new(&agent);
    another_execution.refresh(&agent, vec![], &catalog).unwrap();
}

#[test]
fn catalog_budget_validates_effective_values_instead_of_accumulating_history() {
    let agent = Agent::new(ash_core::ModelId::new("test"), vec![]);
    let catalogs = ["old", "new"].map(|name| {
        Arc::new(ash_core::ModelItem::Context(
            ash_core::ContextUpdate::SkillCatalog {
                entries: vec![ash_core::SkillEntry {
                    name: name.into(),
                    description: "x".repeat(40 * 1024),
                    tools: vec![],
                }],
            }
            .into(),
        ))
    });
    let state = State {
        context_byte_limit: MAX_OUTPUT_BYTES,
        capabilities: Capabilities::new(&agent),
        context: ModelContext::default().with_current(Input::user("input"), catalogs.to_vec()),
        compaction: None,
    };
    state.validate().unwrap();
    assert_eq!(state.context.current().unwrap().1.len(), 2);
}

fn compaction_runner(model: &dyn ModelClient) -> (Runner<'_>, TestReceiver) {
    let agent = Agent::new(ash_core::ModelId::new("test"), vec![]);
    let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
    prefix.push(Input::user("history"), vec![]);
    let (mut runner, receiver) = confirmation_runner(
        model,
        agent,
        prefix.clone().with_current(Input::user("current"), vec![]),
    );
    runner.state.compaction = Some(Arc::new(CompactionPlan {
        covered: ash_core::TurnCursor::EndOfTurn {
            turn_id: TurnId::new(),
        },
        execution: false,
        prefix,
    }));
    (runner, receiver)
}

fn instruction_update(body: &str) -> ash_core::ContextRecord {
    ash_core::ContextUpdate::Instructions {
        files: vec![ash_core::InstructionFile {
            path: "AGENTS.md".into(),
            body: body.into(),
        }],
    }
    .into()
}

#[tokio::test]
async fn chronological_update_preserves_confirmed_baseline() {
    let model = Scripted::default();
    let initial = instruction_update("initial");
    let update = instruction_update("later");
    let context = ModelContext::default()
        .with_baseline(
            vec![initial.clone()],
            ash_core::render_system(std::slice::from_ref(&initial)),
        )
        .with_current(Input::user("input"), vec![]);
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        Agent::new(ash_core::ModelId::new("test"), vec![]),
        context,
    );
    let transition = runner
        .state
        .clone()
        .transition(
            &runner.agent,
            &runner.events.route,
            vec![Part::new(ash_core::ItemBody::Context {
                update: update.clone(),
            })],
        )
        .unwrap();
    let accept = async {
        let TestEvent::Commit(request) = receiver.recv().await.unwrap() else {
            panic!("expected commit")
        };
        assert!(
            matches!(request.parts.as_slice(), [Part { body: PartBody::Output(ash_core::ItemBody::Context { update: value }), .. }] if value == &update)
        );

        request
            .reply
            .send(Ok(request.parts.clone().into()))
            .unwrap();
    };
    let (result, ()) = tokio::join!(runner.confirm(transition), accept);
    result.unwrap();
    assert_eq!(
        runner.state.context.baseline(),
        Some(std::slice::from_ref(&initial))
    );
    assert_eq!(
        runner.state.context.context_updates(),
        vec![initial, update]
    );
}

#[tokio::test]
async fn compaction_atomically_promotes_latest_context_or_preserves_original() {
    #[derive(Clone, Copy)]
    enum Completion {
        Success,
        Failure,
        Cancel,
    }
    struct CompactionModel(Completion);
    impl ModelClient for CompactionModel {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            match self.0 {
                Completion::Success => Ok(Box::pin(futures::stream::iter([
                    Ok(ModelEvent::Text("summary".into())),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ]))),
                Completion::Failure => Err(ProtocolError::InvalidResponse("failed".into())),
                Completion::Cancel => Ok(Box::pin(futures::stream::pending())),
            }
        }
    }
    for completion in [Completion::Success, Completion::Failure, Completion::Cancel] {
        let initial = instruction_update("initial");
        let covered = instruction_update("covered");
        let latest = instruction_update("retained tail");
        let mut prefix = ModelContext::default().with_baseline(
            vec![initial.clone()],
            ash_core::render_system(std::slice::from_ref(&initial)),
        );
        prefix.push(
            Input::user("old"),
            vec![Arc::new(ash_core::ModelItem::Context(covered.clone()))],
        );
        let mut context = prefix.clone();
        context.push(
            Input::user("retained"),
            vec![
                Arc::new(ash_core::ModelItem::Context(latest.clone())),
                Arc::new(ash_core::ModelItem::Text("keep".into())),
            ],
        );
        context = context.with_current(Input::user("current"), vec![]);
        let model = CompactionModel(completion);
        let (mut runner, mut receiver) = confirmation_runner(
            &model,
            Agent::new(ash_core::ModelId::new("test"), vec![]),
            context.clone(),
        );
        runner.state.compaction = Some(Arc::new(CompactionPlan {
            covered: ash_core::TurnCursor::EndOfTurn {
                turn_id: TurnId::new(),
            },
            execution: false,
            prefix,
        }));
        if matches!(completion, Completion::Cancel) {
            runner.cancellation.cancel();
        }
        let accept = async {
            loop {
                if let TestEvent::Commit(request) = receiver.recv().await.unwrap() {
                    match completion {
                        Completion::Success => assert!(matches!(request.parts.as_slice(),
                            [Part { body: PartBody::Output(ash_core::ItemBody::Summary { progress: ash_core::ItemSummary::Finished { .. } }), .. },
                             Part { body: PartBody::Output(ash_core::ItemBody::ContextBaseline { values, .. }), .. }] if values == &vec![latest.clone()])),
                        Completion::Failure => assert!(matches!(
                            request.parts.as_slice(),
                            [Part {
                                body: PartBody::Output(ash_core::ItemBody::Summary {
                                    progress: ash_core::ItemSummary::Failed { .. }
                                }),
                                ..
                            }]
                        )),
                        Completion::Cancel => assert!(matches!(
                            request.parts.as_slice(),
                            [Part {
                                body: PartBody::Output(ash_core::ItemBody::Summary {
                                    progress: ash_core::ItemSummary::Cancelled { .. }
                                }),
                                ..
                            }]
                        )),
                    }

                    request
                        .reply
                        .send(Ok(request.parts.clone().into()))
                        .unwrap();
                    break;
                }
            }
        };
        let (result, ()) = tokio::join!(runner.compact(), accept);
        if matches!(completion, Completion::Success) {
            assert!(result.is_ok());
            assert_eq!(
                runner.state.context.baseline(),
                Some(std::slice::from_ref(&latest))
            );
            assert_eq!(runner.state.context.context_updates(), vec![latest]);
            assert!(runner.state.context.history()[0].1.iter().any(
                |item| matches!(item.as_ref(), ash_core::ModelItem::Text(text) if text == "keep")
            ));
        } else {
            assert!(result.is_err());
            assert_eq!(runner.state.context, context);
            assert_eq!(
                runner.state.context.context_updates(),
                vec![initial, covered, latest]
            );
        }
    }
}

#[tokio::test]
async fn manual_compaction_failure_preserves_extension_continuations_without_current_exchange() {
    struct FailedSummary;
    impl ModelClient for FailedSummary {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            Err(ProtocolError::InvalidResponse("summary failed".into()))
        }
    }

    let extension_tool =
        ash_core::define_tool("extension_tool", "extension tool", |_, (): ()| async {
            Ok("done")
        })
        .unwrap();
    let historical_hash = tools_hash(&[extension_tool.definition()]).unwrap();
    let agent = Agent::new(ash_core::ModelId::new("test"), vec![]);
    assert_ne!(
        historical_hash,
        tools_hash(&Capabilities::new(&agent).definitions(Caller::Model)).unwrap()
    );
    let mut context = ModelContext::default().with_baseline(vec![], "frozen system".into());
    context.push(
        Input::user("history"),
        vec![
            Arc::new(ash_core::ModelItem::Text("previous answer".into())),
            Arc::new(ash_core::ModelItem::Continuation(ash_core::Continuation {
                tools_hash: Some(historical_hash),
                protocol: "anthropic".into(),
                model: "test".into(),
                data: serde_json::json!({"signature": "extension continuation"}),
            })),
        ],
    );
    assert!(context.current().is_none());
    let model = FailedSummary;
    let (mut runner, mut receiver) = confirmation_runner(&model, agent, context.clone());
    let plan = Arc::new(CompactionPlan {
        covered: ash_core::TurnCursor::EndOfTurn {
            turn_id: TurnId::new(),
        },
        execution: false,
        prefix: context.clone(),
    });
    runner.state.compaction = Some(plan.clone());
    let accept = async {
        loop {
            if let TestEvent::Commit(request) = receiver.recv().await.unwrap() {
                assert!(matches!(
                    request.parts.as_slice(),
                    [Part {
                        body: PartBody::Output(ash_core::ItemBody::Summary {
                            progress: ash_core::ItemSummary::Failed { error, .. }
                        }),
                        ..
                    }] if error == "protocol: invalid upstream response: summary failed"
                ));
                request.reply.send(Ok(request.parts.into())).unwrap();
                break;
            }
        }
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(1), async {
        tokio::join!(runner.compact(), accept)
    })
    .await
    .expect(
        "failed manual compaction must confirm its summary without requiring a current exchange",
    );
    assert!(matches!(
        result,
        Err(AshError::Protocol(ProtocolError::InvalidResponse(error))) if error == "summary failed"
    ));
    assert_eq!(runner.state.context, context);
    assert!(Arc::ptr_eq(
        runner.state.compaction.as_ref().unwrap(),
        &plan
    ));
}

#[tokio::test]
async fn rejected_summary_commit_preserves_projection_and_compaction_plan() {
    let model = Scripted {
        responses: Mutex::new([vec![ModelEvent::Text("summary".into())]].into()),
        ..Default::default()
    };
    let (mut runner, mut receiver) = compaction_runner(&model);
    let original = runner.state.context.clone();
    let plan = runner.state.compaction.clone().unwrap();
    let reject = async {
        loop {
            if let TestEvent::Commit(request) = receiver.recv().await.unwrap() {
                assert!(matches!(
                    request.parts[0].body,
                    PartBody::Output(ash_core::ItemBody::Summary {
                        progress: ash_core::ItemSummary::Finished { .. }
                    })
                ));
                request
                    .reply
                    .send(Err(AppError::StorageUnavailable.into()))
                    .unwrap();
                break;
            }
        }
    };
    let (result, ()) = tokio::join!(runner.compact(), reject);
    assert!(result.is_err());
    assert_eq!(runner.state.context, original);
    assert!(Arc::ptr_eq(
        runner.state.compaction.as_ref().unwrap(),
        &plan
    ));
}

#[tokio::test]
async fn invalid_compaction_projection_confirms_failure_instead_of_a_finished_summary() {
    let model = Scripted {
        responses: Mutex::new([vec![ModelEvent::Text("summary".into())]].into()),
        ..Default::default()
    };
    let (mut runner, mut receiver) = compaction_runner(&model);
    let original = runner.state.context.clone();
    let mut invalid_prefix = runner.state.compaction.as_ref().unwrap().prefix.clone();
    invalid_prefix.push(Input::user("not in this execution"), vec![]);
    runner.state.compaction = Some(Arc::new(CompactionPlan {
        covered: ash_core::TurnCursor::EndOfTurn {
            turn_id: TurnId::new(),
        },
        execution: false,
        prefix: invalid_prefix,
    }));
    let accept = async {
        loop {
            if let TestEvent::Commit(request) = receiver.recv().await.unwrap() {
                assert!(matches!(
                    request.parts[0].body,
                    PartBody::Output(ash_core::ItemBody::Summary {
                        progress: ash_core::ItemSummary::Failed { .. }
                    })
                ));

                request
                    .reply
                    .send(Ok(request.parts.clone().into()))
                    .unwrap();
                break;
            }
        }
    };
    let (result, ()) = tokio::join!(runner.compact(), accept);
    assert!(result.is_err());
    assert_eq!(runner.state.context, original);
    assert!(runner.state.compaction.is_some());
}

async fn recorded_execution(
    model: Arc<dyn ModelClient>,
    context: ExecutionContext,
    output: ToolOutput,
    effects: Arc<AtomicUsize>,
) -> (ExecutionOutcome, Vec<Part>) {
    let session = SessionId::new();
    let id = TurnId::new();
    let mut confirmed = ConfirmedParts::default();
    let tool = ash_core::define_tool("effect", "effect", move |_, _: serde_json::Value| {
        let output = output.clone();
        effects.fetch_add(1, Ordering::SeqCst);
        async move { Ok::<_, ToolError>(output) }
    })
    .unwrap();
    let (sender, mut receiver) = test_channel(64);
    let task = tokio::spawn(run(
        model,
        Agent::new(ash_core::ModelId::new("test"), vec![tool]).with_max_context_tokens(100),
        context,
        Execution {
            session_id: session,
            kind: MessageKind::Normal,
            committer: Committer::new(id, sender.clone()),
            events: Events::new(id, "test".into(), sender),
            cancellation: CancellationToken::new(),
            limits: Limits {
                models: Arc::new(Semaphore::new(1)),
            },
        },
    ));
    while let Some(event) = receiver.recv().await {
        if let TestEvent::Commit(request) = event {
            confirmed.confirm(request);
        }
    }
    (task.await.unwrap(), confirmed.parts)
}
#[tokio::test]
async fn streaming_part_boundaries_bypass_the_content_throttle() {
    let (sender, mut receiver) = test_channel(8);
    let events = Events::new(TurnId::new(), "test".into(), sender);
    let capabilities = Capabilities::new(&Agent::new(ash_core::ModelId::new("test"), vec![]));
    let mut accumulator = ResponseAccumulator::new(&capabilities);
    let mut previous = None;
    for event in [
        ModelEvent::Reasoning("thinking".into()),
        ModelEvent::Text("answer".into()),
        ModelEvent::ToolCall {
            id: ash_core::ToolCallId::new(),
            name: "read".into(),
            arguments: "{}".into(),
        },
    ] {
        // A boundary must reach Runtime even immediately after the previous publication.
        accumulator
            .update(Some(&events), event, Usage::default())
            .await
            .unwrap();
        let TestEvent::Tail { parts, .. } =
            receiver.try_recv().expect("new Part publishes immediately")
        else {
            panic!("expected a streaming tail");
        };
        let part = parts.last().unwrap();
        assert_ne!(
            Some(part.id),
            previous,
            "each boundary publishes a new Part"
        );
        previous = Some(part.id);
    }
    accumulator
        .update(
            Some(&events),
            ModelEvent::Text("next".into()),
            Usage::default(),
        )
        .await
        .unwrap();
    receiver
        .try_recv()
        .expect("switching from a tool to text publishes immediately");
    accumulator
        .update(
            Some(&events),
            ModelEvent::Text(" delta".into()),
            Usage::default(),
        )
        .await
        .unwrap();
    assert!(
        receiver.try_recv().is_ok(),
        "every domain delta reaches the single Runtime publisher"
    );
}

#[tokio::test]
async fn streaming_tail_includes_cumulative_usage() {
    let (sender, mut receiver) = test_channel(2);
    let events = Events::new(TurnId::new(), "test".into(), sender);
    let base = Usage {
        input_tokens: 5,
        output_tokens: 2,
        generation_ms: 10,
    };
    let capabilities = Capabilities::new(&Agent::new(ash_core::ModelId::new("test"), vec![]));
    let mut accumulator = ResponseAccumulator::new(&capabilities);
    accumulator
        .update(Some(&events), ModelEvent::Text("streaming".into()), base)
        .await
        .unwrap();
    receiver.recv().await.unwrap();
    accumulator
        .update(
            Some(&events),
            ModelEvent::Usage(ModelUsage {
                input_tokens: Some(12),
                output_tokens: Some(7),
                complete: true,
                ..Default::default()
            }),
            base,
        )
        .await
        .unwrap();
    let TestEvent::Tail { usage, .. } =
        tokio::time::timeout(Duration::from_secs(1), receiver.recv())
            .await
            .unwrap()
            .unwrap()
    else {
        panic!("expected a streaming tail");
    };
    assert_eq!(usage.input_tokens, 17);
    assert_eq!(usage.output_tokens, 9);
    assert!(usage.generation_ms >= base.generation_ms);
}
#[tokio::test]
async fn retry_keeps_usage_without_committing_the_failed_attempts_content() {
    struct Retried(AtomicUsize);
    impl ModelClient for Retried {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let first = self.0.fetch_add(1, Ordering::SeqCst) == 0;
            let (text, input_tokens, output_tokens) = if first {
                ("discarded", 5, 2)
            } else {
                ("confirmed", 12, 7)
            };
            Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text(text.into())),
                Ok(ModelEvent::Usage(ModelUsage {
                    input_tokens: Some(input_tokens),
                    output_tokens: Some(output_tokens),
                    complete: true,
                    ..Default::default()
                })),
                if first {
                    Err(ProtocolError::Request("retry this attempt".into()))
                } else {
                    Ok(ModelEvent::Stop(StopReason::EndTurn))
                },
            ])))
        }
    }
    let model = Arc::new(Retried(AtomicUsize::new(0)));
    let (outcome, parts) = recorded_execution(
        model.clone(),
        ExecutionContext {
            model: ModelContext::default()
                .with_baseline(vec![], String::new())
                .with_current(Input::user("input"), Vec::new()),
            compaction: None,
        },
        "unused".into(),
        Arc::new(AtomicUsize::new(0)),
    )
    .await;
    assert_eq!(model.0.load(Ordering::SeqCst), 2);
    assert_eq!(outcome.result, TurnResult::Stopped(StopReason::EndTurn));
    assert_eq!(outcome.usage.input_tokens, 17);
    assert_eq!(outcome.usage.output_tokens, 9);
    assert_eq!(parts.len(), 2);
    assert!(parts[0].body.text() == Some("confirmed"));
    assert!(matches!(
        parts[1].body,
        PartBody::Output(ash_core::ItemBody::ResponseEnd { .. })
    ));
}
struct Budgeted {
    preparations: AtomicUsize,
    streams: AtomicUsize,
    tokens: usize,
    compaction_tokens: Option<usize>,
    continuation_tokens: Option<usize>,
    retry: bool,
}
impl ModelClient for Budgeted {
    fn prepare(&self, request: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
        self.preparations.fetch_add(1, Ordering::SeqCst);
        let tokens = if request.system.as_deref() == Some(COMPACTION_SYSTEM_PROMPT) {
            self.compaction_tokens.unwrap_or(self.tokens)
        } else if request.context.summary().is_some() {
            self.continuation_tokens.unwrap_or(self.tokens)
        } else {
            self.tokens
        };
        Ok(PreparedModelRequest::with_estimate(
            test_estimate(tokens),
            move || self.stream(request.clone()),
        ))
    }
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        if self.streams.fetch_add(1, Ordering::SeqCst) == 0 && self.retry {
            return Err(ProtocolError::Request("temporary failure".into()));
        }
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("done".into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}
#[tokio::test]
async fn prepared_budget_controls_admission_and_retries_reuse_preparation() {
    for (tokens, accepted) in [(20, true), (101, false)] {
        let model = Arc::new(Budgeted {
            preparations: AtomicUsize::new(0),
            streams: AtomicUsize::new(0),
            tokens,
            compaction_tokens: None,
            continuation_tokens: Some(20),
            retry: true,
        });
        let (outcome, _) = recorded_execution(
            model.clone(),
            ExecutionContext {
                // A protocol-specific estimate must override the generic estimate.
                model: ModelContext::default()
                    .with_current(Input::user("x".repeat(1000)), Vec::new()),
                compaction: None,
            },
            "unused".into(),
            Arc::new(AtomicUsize::new(0)),
        )
        .await;
        assert_eq!(model.preparations.load(Ordering::SeqCst), 1);
        if accepted {
            assert_eq!(outcome.result, TurnResult::Stopped(StopReason::EndTurn));
            assert_eq!(model.streams.load(Ordering::SeqCst), 2);
        } else {
            assert!(matches!(outcome.result, TurnResult::Failed(_)));
            assert_eq!(model.streams.load(Ordering::SeqCst), 0);
        }
    }
}
#[tokio::test]
async fn manual_and_automatic_compaction_publish_the_same_block_lifecycle() {
    #[derive(Clone, Copy)]
    enum Completion {
        Success,
        Failure,
        Cancel,
    }
    struct SummaryModel(Completion);
    impl ModelClient for SummaryModel {
        fn prepare(
            &self,
            request: ModelRequest,
        ) -> Result<PreparedModelRequest<'_>, ProtocolError> {
            let tokens = if request.context.summary().is_some() {
                20
            } else {
                97
            };
            Ok(PreparedModelRequest::with_estimate(
                test_estimate(tokens),
                move || self.stream(request.clone()),
            ))
        }
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            if request.system.as_deref() == Some(COMPACTION_SYSTEM_PROMPT) {
                match self.0 {
                    Completion::Failure => {
                        return Ok(Box::pin(futures::stream::once(async {
                            Err(ProtocolError::InvalidResponse("summary failed".into()))
                        })))
                    }
                    Completion::Cancel => return Ok(Box::pin(futures::stream::pending())),
                    Completion::Success => {}
                }
            }
            Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text("summary or answer".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }
    for kind in [MessageKind::Compaction, MessageKind::Normal] {
        for completion in [Completion::Success, Completion::Failure, Completion::Cancel] {
            let (sender, mut receiver) = test_channel(8);
            let id = TurnId::new();
            let mut confirmed = ConfirmedParts::default();
            let cancellation = CancellationToken::new();
            let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
            prefix.push(Input::user("old input"), Vec::new());
            let task = tokio::spawn(run(
                Arc::new(SummaryModel(completion)),
                Agent::new(ash_core::ModelId::new("test"), vec![]).with_max_context_tokens(100),
                ExecutionContext {
                    model: prefix
                        .clone()
                        .with_current(Input::user("current"), Vec::new()),
                    compaction: Some(CompactionPlan {
                        covered: ash_core::TurnCursor::EndOfTurn {
                            turn_id: TurnId::new(),
                        },
                        execution: false,
                        prefix,
                    }),
                },
                Execution {
                    session_id: SessionId::new(),
                    kind,
                    committer: Committer::new(id, sender.clone()),
                    events: Events::new(id, "test".into(), sender),
                    cancellation: cancellation.clone(),
                    limits: Limits {
                        models: Arc::new(Semaphore::new(1)),
                    },
                },
            ));
            let mut running_id = None;
            while let Some(event) = receiver.recv().await {
                match event {
                    TestEvent::Tail { parts, .. } => {
                        if let Some(part) = parts.iter().find(|p| {
                            matches!(
                                p.body,
                                PartBody::Output(ash_core::ItemBody::Summary {
                                    progress: ash_core::ItemSummary::Running { .. },
                                    ..
                                })
                            )
                        }) {
                            running_id = Some(part.id);
                            if matches!(completion, Completion::Cancel) {
                                cancellation.cancel();
                            }
                        }
                    }
                    TestEvent::Commit(request) => confirmed.confirm(request),
                    TestEvent::Tool => panic!("compaction never invokes a tool"),
                }
            }
            let outcome = task.await.unwrap();
            let part = confirmed
                .parts
                .iter()
                .find(|p| Some(p.id) == running_id)
                .unwrap();
            match (&part.body, completion) {
                (
                    PartBody::Output(ash_core::ItemBody::Summary {
                        progress: ash_core::ItemSummary::Finished { text, .. },
                    }),
                    Completion::Success,
                ) => {
                    assert_eq!(text, "summary or answer");
                    assert_eq!(outcome.result, TurnResult::Stopped(StopReason::EndTurn));
                }
                (
                    PartBody::Output(ash_core::ItemBody::Summary {
                        progress: ash_core::ItemSummary::Failed { error, .. },
                        ..
                    }),
                    Completion::Failure,
                ) => {
                    assert!(error.contains("summary failed"));
                    assert!(matches!(outcome.result, TurnResult::Failed(_)));
                }
                (
                    PartBody::Output(ash_core::ItemBody::Summary {
                        progress: ash_core::ItemSummary::Cancelled { .. },
                        ..
                    }),
                    Completion::Cancel,
                ) => {
                    assert_eq!(outcome.result, TurnResult::Cancelled);
                }
                _ => panic!("unexpected compaction completion"),
            }
        }
    }
}

#[tokio::test]
async fn compaction_starts_the_request_validated_before_confirmation() {
    let model = Arc::new(Budgeted {
        preparations: AtomicUsize::new(0),
        streams: AtomicUsize::new(0),
        tokens: 97,
        compaction_tokens: Some(20),
        continuation_tokens: Some(20),
        retry: false,
    });
    let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
    prefix.push(Input::user("old"), Vec::new());
    let (outcome, parts) = recorded_execution(
        model.clone(),
        ExecutionContext {
            model: prefix
                .clone()
                .with_current(Input::user("current"), Vec::new()),
            compaction: Some(CompactionPlan {
                covered: ash_core::TurnCursor::EndOfTurn {
                    turn_id: TurnId::new(),
                },
                execution: false,
                prefix,
            }),
        },
        "unused".into(),
        Arc::new(AtomicUsize::new(0)),
    )
    .await;
    assert_eq!(outcome.result, TurnResult::Stopped(StopReason::EndTurn));
    assert!(matches!(
        parts[0].body,
        PartBody::Output(ash_core::ItemBody::Summary {
            progress: ash_core::ItemSummary::Finished { .. },
        })
    ));
    // Initial request, summary request, then the accepted continuation request.
    assert_eq!(model.preparations.load(Ordering::SeqCst), 3);
    assert_eq!(model.streams.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn rejected_summary_commit_never_starts_the_validated_request() {
    let model = Arc::new(Budgeted {
        preparations: AtomicUsize::new(0),
        streams: AtomicUsize::new(0),
        tokens: 97,
        compaction_tokens: Some(20),
        continuation_tokens: Some(20),
        retry: false,
    });
    let id = TurnId::new();
    let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
    prefix.push(Input::user("old"), Vec::new());
    let (sender, mut receiver) = test_channel(8);
    let task = tokio::spawn(run(
        model.clone(),
        Agent::new(ash_core::ModelId::new("test"), vec![]).with_max_context_tokens(100),
        ExecutionContext {
            model: prefix
                .clone()
                .with_current(Input::user("current"), Vec::new()),
            compaction: Some(CompactionPlan {
                covered: ash_core::TurnCursor::EndOfTurn {
                    turn_id: TurnId::new(),
                },
                execution: false,
                prefix,
            }),
        },
        Execution {
            session_id: SessionId::new(),
            kind: MessageKind::Normal,
            committer: Committer::new(id, sender.clone()),
            events: Events::new(id, "test".into(), sender),
            cancellation: CancellationToken::new(),
            limits: Limits {
                models: Arc::new(Semaphore::new(1)),
            },
        },
    ));
    while let Some(event) = receiver.recv().await {
        if let TestEvent::Commit(request) = event {
            assert!(matches!(
                request.parts[0].body,
                PartBody::Output(ash_core::ItemBody::Summary {
                    progress: ash_core::ItemSummary::Finished { .. },
                })
            ));
            request
                .reply
                .send(Err(AppError::StorageUnavailable.into()))
                .unwrap();
        }
    }
    let outcome = task.await.unwrap();
    assert_eq!(
        outcome.result,
        TurnResult::Failed(AppError::StorageUnavailable.to_string())
    );
    assert_eq!(model.preparations.load(Ordering::SeqCst), 3);
    assert_eq!(model.streams.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn compaction_rejects_prepared_wire_budget_before_starting_a_stream() {
    let model = Arc::new(Budgeted {
        preparations: AtomicUsize::new(0),
        streams: AtomicUsize::new(0),
        tokens: 97,
        compaction_tokens: Some(101),
        continuation_tokens: Some(20),
        retry: false,
    });
    let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
    prefix.push(Input::user("old"), Vec::new());
    let (outcome, _) = recorded_execution(
        model.clone(),
        ExecutionContext {
            model: prefix
                .clone()
                .with_current(Input::user("current"), Vec::new()),
            compaction: Some(CompactionPlan {
                covered: ash_core::TurnCursor::EndOfTurn {
                    turn_id: TurnId::new(),
                },
                execution: false,
                prefix,
            }),
        },
        "unused".into(),
        Arc::new(AtomicUsize::new(0)),
    )
    .await;
    assert_eq!(
        outcome.result,
        TurnResult::Failed(
            AshError::from(compaction::CompactionError::InputLimit {
                tokens: 101,
                budget: 100
            })
            .to_string(),
        )
    );
    assert_eq!(model.preparations.load(Ordering::SeqCst), 2);
    assert_eq!(model.streams.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn compaction_does_not_publish_a_finished_summary_when_the_reduced_request_still_overflows() {
    let model = Arc::new(Budgeted {
        preparations: AtomicUsize::new(0),
        streams: AtomicUsize::new(0),
        tokens: 101,
        compaction_tokens: Some(20),
        continuation_tokens: Some(101),
        retry: false,
    });
    let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
    prefix.push(Input::user("old"), Vec::new());
    let (outcome, parts) = recorded_execution(
        model,
        ExecutionContext {
            model: prefix
                .clone()
                .with_current(Input::user("current"), Vec::new()),
            compaction: Some(CompactionPlan {
                covered: ash_core::TurnCursor::EndOfTurn {
                    turn_id: TurnId::new(),
                },
                execution: false,
                prefix,
            }),
        },
        "unused".into(),
        Arc::new(AtomicUsize::new(0)),
    )
    .await;

    assert!(
        matches!(outcome.result, TurnResult::Failed(error) if error.contains("after compaction"))
    );
    assert!(matches!(
        parts.as_slice(),
        [Part {
            body: PartBody::Output(ash_core::ItemBody::Summary {
                progress: ash_core::ItemSummary::Failed { error, .. },
            }),
            ..
        }] if error.contains("after compaction")
    ));
}

fn tool_event() -> ModelEvent {
    ModelEvent::ToolCall {
        id: ash_core::ToolCallId::new(),
        name: "effect".into(),
        arguments: "{}".into(),
    }
}
#[tokio::test]
async fn automatic_compaction_keeps_tool_results_confirmed_after_loading_context() {
    let mut prefix = ModelContext::default().with_baseline(vec![], String::new());
    prefix.push(
        Input::user("old"),
        vec![Arc::new(ash_core::ModelItem::Text("answer".into()))],
    );
    let mut context = prefix.clone();
    context.push(
        Input::user("retained"),
        vec![Arc::new(ash_core::ModelItem::Text(
            "retained answer".into(),
        ))],
    );
    let context = context.with_current(Input::user("current"), Vec::new());
    let model = Arc::new(Scripted {
        responses: Mutex::new(VecDeque::from([
            vec![
                ModelEvent::Reasoning("thought".into()),
                ModelEvent::Text("working".into()),
                tool_event(),
                ModelEvent::Continuation(ash_core::Continuation {
                    tools_hash: None,
                    protocol: "test".into(),
                    model: "test".into(),
                    data: serde_json::json!({"private":"old prefix"}),
                }),
            ],
            vec![ModelEvent::Text("summary".into())],
            vec![ModelEvent::Text("done".into())],
        ])),
        requests: Mutex::new(Vec::new()),
        compact_after_output: true,
    });
    let effects = Arc::new(AtomicUsize::new(0));
    let (outcome, parts) = recorded_execution(
        model.clone(),
        ExecutionContext {
            model: context,
            compaction: Some(CompactionPlan {
                covered: ash_core::TurnCursor::EndOfTurn {
                    turn_id: TurnId::new(),
                },
                execution: false,
                prefix,
            }),
        },
        "tool result".into(),
        effects.clone(),
    )
    .await;
    assert_eq!(outcome.result, TurnResult::Stopped(StopReason::EndTurn));
    assert_eq!(effects.load(Ordering::SeqCst), 1);
    assert!(parts.iter().any(|part| matches!(
        part.body,
        PartBody::Output(ash_core::ItemBody::Summary { .. })
    )));
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let resumed = &requests[2].context;
    assert_eq!(resumed.summary(), Some("summary"));
    assert_eq!(resumed.history().len(), 1);
    assert_eq!(resumed.history()[0].0.text(), "retained");
    let (input, items) = resumed.current().unwrap();
    assert_eq!(input.text(), "current");
    assert!(items.iter().any(|item| matches!(item.as_ref(), ash_core::ModelItem::Thought { text, .. } if text == "thought")));
    assert!(items
        .iter()
        .any(|item| matches!(item.as_ref(), ash_core::ModelItem::Text(text) if text == "working")));
    assert_eq!(
        items
            .iter()
            .filter_map(|item| item.tool_call())
            .next()
            .unwrap()
            .result
            .as_ref()
            .unwrap()
            .text,
        "tool result"
    );
    assert!(!items
        .iter()
        .any(|item| matches!(item.as_ref(), ash_core::ModelItem::Continuation(_))));
}
#[tokio::test]
async fn inbox_compacts_confirmed_content_before_accepting_a_batch_over_the_byte_budget() {
    let model = Scripted {
        responses: Mutex::new(VecDeque::from([vec![ModelEvent::Text("summary".into())]])),
        ..Default::default()
    };
    let tail = Part::text("confirmed");
    let context = ModelContext::default()
        .with_baseline(vec![], String::new())
        .with_current(
            Input::from("initial"),
            vec![Arc::new(ash_core::ModelItem::Text(
                "x".repeat(6 * 1024 * 1024),
            ))],
        );
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        Agent::new(ash_core::ModelId::new("test"), vec![]),
        context,
    );
    runner.confirmed_tail = Some(ItemId::from(uuid::Uuid::from(tail.id)));
    runner.events = runner.events.with_inbox();
    let input = Arc::new(Input::from(format!(
        "pending input {}",
        "y".repeat(3 * 1024 * 1024)
    )));
    let receipt_id = PartId::new();
    let input_id = ItemId::new();
    let serve = async {
        let EngineEvent::Inbox { reply, .. } = receiver.receiver.recv().await.unwrap() else {
            panic!("expected inbox request");
        };
        assert!(reply
            .send(Ok(Some(InputBatch {
                part_id: receipt_id,
                inputs: vec![InboxInput {
                    id: input_id,
                    content: input.clone()
                }],
            })))
            .is_ok());
        let mut batches = Vec::new();
        while batches.len() < 2 {
            if let TestEvent::Commit(request) = receiver.recv().await.unwrap() {
                batches.push(request.parts.clone());
                request.reply.send(Ok(request.parts.into())).unwrap();
            }
        }
        batches
    };
    let (received, batches) = tokio::join!(runner.receive(), serve);
    assert!(received.unwrap().is_some());
    assert!(
        matches!(&batches[0][0].body, PartBody::Output(ash_core::ItemBody::Summary { progress: ash_core::ItemSummary::Finished { covered: ash_core::TurnCursor::ThroughItem { item_id, .. }, .. } }) if *item_id == ItemId::from(uuid::Uuid::from(tail.id)))
    );
    assert_eq!(batches[1][0].id, receipt_id);
    assert!(
        matches!(&batches[1][0].body, PartBody::Received { input_ids } if input_ids == &[input_id])
    );
    assert_eq!(runner.state.context.summary(), Some("summary"));
    assert!(
        matches!(runner.state.context.current().unwrap().1, [item] if matches!(item.as_ref(), ash_core::ModelItem::Input(value) if value.as_ref() == input.as_ref()))
    );
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(!requests[0]
        .context
        .current()
        .unwrap()
        .0
        .text()
        .contains("pending input"));
}

#[tokio::test]
async fn automatic_compaction_can_cover_a_confirmed_prefix_of_the_current_execution() {
    let model = Arc::new(Scripted {
        responses: Mutex::new(VecDeque::from([
            vec![ModelEvent::Text("working".into()), tool_event()],
            vec![ModelEvent::Text("summary".into())],
            vec![ModelEvent::Text("done".into())],
        ])),
        requests: Mutex::new(Vec::new()),
        compact_after_output: true,
    });
    let (outcome, parts) = recorded_execution(
        model.clone(),
        ExecutionContext {
            model: ModelContext::default()
                .with_baseline(vec![], String::new())
                .with_current(Input::user("current"), vec![]),
            compaction: None,
        },
        "tool result".into(),
        Arc::new(AtomicUsize::new(0)),
    )
    .await;
    assert_eq!(outcome.result, TurnResult::Stopped(StopReason::EndTurn));
    let cursor = parts
        .iter()
        .find_map(|part| match &part.body {
            PartBody::Output(ash_core::ItemBody::Summary {
                progress:
                    ash_core::ItemSummary::Finished {
                        covered: ash_core::TurnCursor::ThroughItem { item_id, .. },
                        ..
                    },
            }) => Some(*item_id),
            _ => None,
        })
        .unwrap();
    assert!(parts
        .iter()
        .any(|part| ItemId::from(uuid::Uuid::from(part.id)) == cursor
            && matches!(
                part.body,
                PartBody::Output(ash_core::ItemBody::ResponseEnd { .. })
            )));
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let resumed = &requests[2].context;
    assert_eq!(resumed.summary(), Some("summary"));
    assert!(resumed.history().is_empty());
    assert!(resumed.current().unwrap().1.is_empty());
    assert!(requests[1]
        .context
        .current()
        .unwrap()
        .0
        .text()
        .contains("tool result"));
}

#[tokio::test]
async fn confirms_bounded_text_after_images_before_the_next_model_request() {
    for bytes in [100 * 1024, 9 * 1024 * 1024] {
        let model = Arc::new(Scripted {
            responses: Mutex::new(VecDeque::from([
                vec![tool_event()],
                vec![ModelEvent::Text("done".into())],
            ])),
            requests: Mutex::new(Vec::new()),
            compact_after_output: false,
        });
        let output = ToolOutput::with_attachments(
            "before image",
            vec![
                ash_core::Content::Image {
                    media_type: "image/png".into(),
                    data: vec![1, 2, 3].into(),
                },
                ash_core::Content::Text("x".repeat(bytes)),
            ],
        );
        let expected = limit_tool_result(Ok(output.clone())).unwrap();
        let (outcome, parts) = recorded_execution(
            model.clone(),
            ExecutionContext {
                model: ModelContext::default()
                    .with_baseline(vec![], String::new())
                    .with_current(Input::user("input"), Vec::new()),
                compaction: None,
            },
            output,
            Arc::new(AtomicUsize::new(0)),
        )
        .await;
        assert_eq!(outcome.result, TurnResult::Stopped(StopReason::EndTurn));
        let confirmed = parts.iter().find_map(Part::tool_call).unwrap();
        assert_eq!(confirmed.result.as_ref().unwrap(), &expected);
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let resumed = requests[1]
            .context
            .current()
            .unwrap()
            .1
            .iter()
            .find_map(|item| item.tool_call())
            .unwrap();
        assert_eq!(resumed.result.as_ref().unwrap(), &expected);
    }
}

#[tokio::test]
async fn tool_images_use_content_bytes_and_reject_oversized_results_before_confirmation() {
    for (bytes, accepted) in [(3 * 1024 * 1024, true), (8 * 1024 * 1024, false)] {
        let model = Arc::new(Scripted {
            responses: Mutex::new(VecDeque::from([
                vec![tool_event()],
                vec![ModelEvent::Text("done".into())],
            ])),
            requests: Mutex::new(Vec::new()),
            compact_after_output: false,
        });
        let output = ToolOutput::with_attachments(
            "image",
            vec![ash_core::Content::Image {
                media_type: "image/png".into(),
                data: vec![255; bytes].into(),
            }],
        );
        let (outcome, parts) = recorded_execution(
            model.clone(),
            ExecutionContext {
                model: ModelContext::default()
                    .with_baseline(vec![], String::new())
                    .with_current(Input::user("input"), Vec::new()),
                compaction: None,
            },
            output.clone(),
            Arc::new(AtomicUsize::new(0)),
        )
        .await;
        if accepted {
            assert_eq!(outcome.result, TurnResult::Stopped(StopReason::EndTurn));
            let requests = model.requests.lock().unwrap();
            let call = requests[1]
                .context
                .current()
                .unwrap()
                .1
                .iter()
                .find_map(|item| item.tool_call())
                .unwrap();
            assert_eq!(call.result.as_ref().unwrap(), &output);
            assert!(parts.iter().any(|part| part.tool_call().is_some()));
        } else {
            assert!(matches!(outcome.result, TurnResult::Failed(_)));
            assert!(parts.is_empty());
            assert_eq!(model.requests.lock().unwrap().len(), 1);
        }
    }
}
struct Fake {
    calls: Arc<AtomicUsize>,
    duplicate: bool,
}
impl ModelClient for Fake {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut events = vec![Ok(ModelEvent::ToolCall {
            id: ash_core::ToolCallId::from_provider("same"),
            name: "effect".into(),
            arguments: "{}".into(),
        })];
        if self.duplicate {
            events.push(Ok(ModelEvent::ToolCall {
                id: ash_core::ToolCallId::from_provider("same"),
                name: "effect".into(),
                arguments: "{}".into(),
            }));
        }
        events.push(Ok(ModelEvent::Stop(StopReason::EndTurn)));
        Ok(Box::pin(futures::stream::iter(events)))
    }
}
fn execution(
    duplicate: bool,
) -> (
    tokio::task::JoinHandle<ExecutionOutcome>,
    TestReceiver,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    let calls = Arc::new(AtomicUsize::new(0));
    let effects = Arc::new(AtomicUsize::new(0));
    let effect = effects.clone();
    let tool = ash_core::define_tool("effect", "effect", move |_, _: serde_json::Value| {
        let effect = effect.clone();
        async move {
            effect.fetch_add(1, Ordering::SeqCst);
            Ok::<_, ToolError>("done")
        }
    })
    .unwrap();
    let agent = Agent::new(ash_core::ModelId::new("test"), vec![tool]);
    let context = ExecutionContext {
        model: ModelContext::default()
            .with_baseline(vec![], String::new())
            .with_current(Input::user("input"), Vec::new()),
        compaction: None,
    };
    let (sender, receiver) = test_channel(64);
    let id = TurnId::new();
    let committer = Committer::new(id, sender.clone());
    let events = Events::new(id, "test".into(), sender);
    let model = Arc::new(Fake {
        calls: calls.clone(),
        duplicate,
    });
    let task = tokio::spawn(run(
        model,
        agent,
        context,
        Execution {
            session_id: SessionId::new(),
            kind: MessageKind::Normal,
            committer,
            events,
            cancellation: CancellationToken::new(),
            limits: Limits {
                models: Arc::new(Semaphore::new(1)),
            },
        },
    ));
    (task, receiver, calls, effects)
}
fn batch_runner(
    model: &dyn ModelClient,
    tool: Arc<dyn ash_core::Tool>,
    cancellation: CancellationToken,
) -> (Runner<'_>, TestReceiver) {
    let (sender, receiver) = test_channel(64);
    let id = TurnId::new();
    let agent = Agent::new(ash_core::ModelId::new("test"), vec![tool]);
    let state = State {
        context_byte_limit: MAX_OUTPUT_BYTES,
        capabilities: Capabilities::new(&agent),
        context: ModelContext::default(),
        compaction: None,
    };
    (
        Runner {
            background: Default::default(),
            initial_accepted: false,
            initial_permit: None,
            confirmed_tail: None,
            response_boundaries: Vec::new(),
            last_prompt: None,
            model,
            agent,
            state,
            session_id: SessionId::new(),
            committer: Committer::new(id, sender.clone()),
            events: Events::new(id, "test".into(), sender),
            cancellation,
            limits: Limits {
                models: Arc::new(Semaphore::new(1)),
            },
            usage: Usage::default(),
            stats: ModelCallStats::default(),
        },
        receiver,
    )
}

struct McpPolicyProbe {
    timeout: ToolTimeout,
}

#[async_trait::async_trait]
impl ash_core::Tool for McpPolicyProbe {
    fn name(&self) -> &str {
        "remote_policy"
    }
    fn description(&self) -> &str {
        "Report the execution policy applied by Runner"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }
    fn timeout(&self) -> ToolTimeout {
        self.timeout
    }
    async fn execute(
        &self,
        context: ToolContext,
        arguments: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        assert_eq!(arguments, serde_json::json!({"value": 42}));
        Ok(context.deadline.is_none().to_string().into())
    }
}

fn mcp_policy_runner(model: &dyn ModelClient, timeout: ToolTimeout) -> (Runner<'_>, TestReceiver) {
    let ordinary =
        ash_core::define_tool("ordinary", "ordinary", |_, (): ()| async { Ok("ordinary") })
            .unwrap();
    let (mut runner, receiver) = batch_runner(model, ordinary, CancellationToken::new());
    runner
        .state
        .capabilities
        .refresh(
            &runner.agent,
            vec![(
                "mcp".into(),
                ash_core::ToolContribution {
                    tools: vec![Arc::new(McpPolicyProbe { timeout })],
                    policy: ash_core::ToolPolicy::Mcp,
                },
            )],
            &ash_core::EffectiveContext::default(),
        )
        .unwrap();
    (runner, receiver)
}

async fn direct_call(
    executor: &ToolExecutor<'_>,
    name: &str,
    arguments: serde_json::Value,
) -> Part {
    let mut part = Part::new(ash_core::ItemBody::Tool {
        preview: Default::default(),
        call_id: ash_core::ToolCallId::new(),
        name: name.into(),
        progress: ToolProgress::Preparing {
            input_text: arguments.to_string(),
        },
    });
    executor.run_model_call(&mut part).await.unwrap();
    part
}

#[tokio::test]
async fn invalid_calls_publish_running_and_failed_without_executing() {
    let model = Fake {
        calls: Arc::new(AtomicUsize::new(0)),
        duplicate: false,
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let tool = ash_core::define_tool("probe", "test", move |_, _: serde_json::Value| {
        counter.fetch_add(1, Ordering::SeqCst);
        async { Ok("ok") }
    })
    .unwrap();
    let (runner, mut events) = batch_runner(&model, tool, CancellationToken::new());
    let executor = ToolExecutor::new(&runner, &runner.state.capabilities);
    for (name, raw, error) in [
        ("probe", "{", "invalid tool arguments"),
        ("missing", "{}", "unknown tool: missing"),
    ] {
        let mut part = Part::new(ash_core::ItemBody::Tool {
            preview: Default::default(),
            call_id: ash_core::ToolCallId::new(),
            name: name.into(),
            progress: ToolProgress::Preparing {
                input_text: raw.into(),
            },
        });
        executor.run_model_call(&mut part).await.unwrap();
        let EngineEvent::Tool { part: running, .. } = events.receiver.try_recv().unwrap() else {
            panic!("expected running event");
        };
        assert_eq!(running.id, part.id);
        assert!(matches!(
            running.body.output(),
            Some(ash_core::ItemBody::Tool {
                progress: ToolProgress::Running { .. },
                ..
            })
        ));
        let EngineEvent::Tool { part: finished, .. } = events.receiver.try_recv().unwrap() else {
            panic!("expected finished event");
        };
        assert_eq!(*finished, part);
        let call = part.tool_call().unwrap();
        assert!(call.result.unwrap_err().contains(error));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn mcp_calls_apply_the_target_timeout_policy() {
    let model = Fake {
        calls: Arc::new(AtomicUsize::new(0)),
        duplicate: false,
    };
    for (timeout, expected) in [
        (ToolTimeout::Disabled, "true"),
        (ToolTimeout::Default, "false"),
    ] {
        let (runner, _receiver) = mcp_policy_runner(&model, timeout);
        let executor = ToolExecutor::new(&runner, &runner.state.capabilities);
        let part = direct_call(
            &executor,
            crate::mcp_discovery::CALL,
            serde_json::json!({"name": "remote_policy", "arguments": {"value": 42}}),
        )
        .await;
        let output = part.tool_call().unwrap().result.unwrap();
        assert_eq!(output.text, expected);
    }
}

#[tokio::test]
async fn tool_leaves_non_preparing_parts_unchanged_without_events() {
    let tool = ash_core::define_tool("effect", "effect", |_, _: serde_json::Value| async {
        Ok::<_, ToolError>(ToolOutput::default())
    })
    .unwrap();
    let model = Fake {
        calls: Arc::new(AtomicUsize::new(0)),
        duplicate: false,
    };
    let (runner, mut receiver) = batch_runner(&model, tool, CancellationToken::new());
    let mut parts = vec![Part::text("unchanged")];
    for progress in [
        ToolProgress::Running {
            input: serde_json::json!({"running": true}),
        },
        ToolProgress::Finished {
            input: serde_json::json!({"finished": true}),
            result: Ok(ToolOutput::default()),
        },
    ] {
        parts.push(Part::new(ash_core::ItemBody::Tool {
            preview: Default::default(),
            call_id: ash_core::ToolCallId::new(),
            name: "effect".into(),
            progress,
        }));
    }
    let original = parts.clone();
    for part in &mut parts {
        ToolExecutor::new(&runner, &runner.state.capabilities)
            .run_model_call(part)
            .await
            .unwrap();
    }
    assert_eq!(parts, original);
    assert!(matches!(
        receiver.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn all_tools_run_concurrently_and_preserve_part_order() {
    const CALLS: usize = 20;
    let barrier = Arc::new(tokio::sync::Barrier::new(CALLS));
    let tool = ash_core::define_tool("effect", "effect", move |_, index: usize| {
        let barrier = barrier.clone();
        async move {
            barrier.wait().await;
            Ok::<_, ToolError>(index.to_string())
        }
    })
    .unwrap();
    let model = Fake {
        calls: Arc::new(AtomicUsize::new(0)),
        duplicate: false,
    };
    let (runner, _receiver) = batch_runner(&model, tool, CancellationToken::new());
    let mut parts = (0..CALLS + 2)
        .map(|index| {
            if matches!(index, 0 | 7) {
                Part::text(format!("text {index}"))
            } else {
                Part::new(ash_core::ItemBody::Tool {
                    preview: Default::default(),
                    call_id: ash_core::ToolCallId::new(),
                    name: "effect".into(),
                    progress: ToolProgress::Preparing {
                        input_text: index.to_string(),
                    },
                })
            }
        })
        .collect::<Vec<_>>();
    let original = parts.clone();
    tokio::time::timeout(
        Duration::from_secs(2),
        runner.run_tools(&runner.state.capabilities, &mut parts),
    )
    .await
    .expect("all tools reach the barrier together")
    .unwrap();
    for (index, (part, original)) in parts.iter().zip(&original).enumerate() {
        assert_eq!(part.id, original.id);
        if matches!(index, 0 | 7) {
            assert_eq!(part, original);
        } else {
            assert_eq!(
                part.tool_call().unwrap().result.as_ref().unwrap().text,
                index.to_string()
            );
        }
    }
}

#[tokio::test]
async fn tool_batches_finish_all_cancelled_calls() {
    let effects = Arc::new(AtomicUsize::new(0));
    let tool = ash_core::define_tool("effect", "effect", {
        let effects = effects.clone();
        move |context, _: serde_json::Value| {
            effects.fetch_add(1, Ordering::SeqCst);
            context.cancellation.cancel();
            std::future::pending::<Result<ToolOutput, ToolError>>()
        }
    })
    .unwrap();
    let model = Fake {
        calls: Arc::new(AtomicUsize::new(0)),
        duplicate: false,
    };
    let (runner, mut receiver) = batch_runner(&model, tool, CancellationToken::new());
    let mut parts = (0..9)
        .map(|_| {
            Part::new(ash_core::ItemBody::Tool {
                preview: Default::default(),
                call_id: ash_core::ToolCallId::new(),
                name: "effect".into(),
                progress: ToolProgress::Preparing {
                    input_text: "{}".into(),
                },
            })
        })
        .collect::<Vec<_>>();
    tokio::time::timeout(
        Duration::from_secs(2),
        runner.run_tools(&runner.state.capabilities, &mut parts),
    )
    .await
    .expect("cancellation finishes all calls")
    .unwrap();
    assert_eq!(effects.load(Ordering::SeqCst), 1);
    assert!(parts.iter().all(|part| matches!(&part.body,
        PartBody::Output(ash_core::ItemBody::Tool { progress: ToolProgress::Finished { result: Err(error), .. }, .. })
        if error == &ToolError::Cancelled.to_string())));
    let mut publications = 0;
    while receiver.try_recv().is_ok() {
        publications += 1;
    }
    assert_eq!(publications, 18);
}

#[tokio::test]
async fn duplicate_tool_ids_fail_before_executing_effects() {
    let (task, mut events, calls, effects) = execution(true);
    while events.recv().await.is_some() {}
    let outcome = task.await.unwrap();
    assert!(matches!(outcome.result, TurnResult::Failed(_)));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(effects.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn rejected_commit_prevents_the_next_model_call() {
    let (task, mut events, calls, effects) = execution(false);
    while let Some(event) = events.recv().await {
        if let TestEvent::Commit(request) = event {
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert_eq!(effects.load(Ordering::SeqCst), 1);
            request
                .reply
                .send(Err(AppError::StorageUnavailable.into()))
                .unwrap();
            break;
        }
    }
    let outcome = task.await.unwrap();
    assert!(matches!(outcome.result, TurnResult::Failed(_)));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
struct RefreshedTools {
    revision: Arc<AtomicUsize>,
    effect: Arc<AtomicUsize>,
    change_definition: bool,
}
#[async_trait::async_trait]
impl ash_core::Extension for RefreshedTools {
    fn id(&self) -> &str {
        "mcp"
    }
    async fn prepare(
        &self,
        _: &ash_core::PrepareContext<'_>,
    ) -> Result<ash_core::PrepareOutput, AshError> {
        let version = self.revision.load(Ordering::SeqCst);
        let effect = self.effect.clone();
        let description = if self.change_definition && version > 0 {
            "changed schema contract"
        } else {
            "stable remote tool"
        };
        let tool = ash_core::define_tool("remote", description, move |_, _: serde_json::Value| {
            effect.store(version + 1, Ordering::SeqCst);
            async { Ok::<_, ToolError>("remote result") }
        })?;
        Ok(ash_core::PrepareOutput {
            sections: vec![ash_core::ContextUpdate::McpCatalog {
                servers: vec![ash_core::McpServerListing {
                    name: "server".into(),
                    description: "catalog".into(),
                    instructions: String::new(),
                    tools: vec![],
                }],
            }],
            tools: Some(ash_core::ToolContribution {
                tools: vec![tool],
                policy: ash_core::ToolPolicy::Mcp,
            }),
        })
    }
}
async fn prepared_execution(
    model: Arc<Scripted>,
    agent: Agent,
    reject: bool,
) -> (ExecutionOutcome, Vec<Part>) {
    let id = TurnId::new();
    let mut confirmed = ConfirmedParts::default();
    let (sender, mut receiver) = test_channel(64);
    let task = tokio::spawn(run(
        model,
        agent,
        ExecutionContext {
            model: ModelContext::default().with_current(Input::user("input"), vec![]),
            compaction: None,
        },
        Execution {
            session_id: SessionId::new(),
            kind: MessageKind::Normal,
            committer: Committer::new(id, sender.clone()),
            events: Events::new(id, "test".into(), sender),
            cancellation: CancellationToken::new(),
            limits: Limits {
                models: Arc::new(Semaphore::new(1)),
            },
        },
    ));
    while let Some(event) = receiver.recv().await {
        if let TestEvent::Commit(request) = event {
            if reject {
                let _ = request.reply.send(Err(AppError::StorageUnavailable.into()));
            } else {
                confirmed.confirm(request);
            }
        }
    }
    (task.await.unwrap(), confirmed.parts)
}
#[tokio::test]
async fn model_requests_observe_environment_changes_without_rewriting_the_execution_system() {
    struct EnvironmentSnapshot {
        day: Arc<AtomicUsize>,
        observations: Arc<AtomicUsize>,
    }
    #[async_trait::async_trait]
    impl ash_core::Extension for EnvironmentSnapshot {
        fn id(&self) -> &str {
            "environment"
        }

        async fn prepare(
            &self,
            context: &ash_core::PrepareContext<'_>,
        ) -> Result<ash_core::PrepareOutput, AshError> {
            assert!(!matches!(
                context.boundary,
                ash_core::PrepareBoundary::ToolBatch
            ));
            self.observations.fetch_add(1, Ordering::SeqCst);
            Ok(ash_core::PrepareOutput {
                sections: vec![ash_core::ContextUpdate::Environment {
                    environment: ash_core::EnvironmentContext {
                        cwd: "/workspace".into(),
                        date: format!("2026-11-{:02}", self.day.load(Ordering::SeqCst)),
                        utc_offset: "+08:00".into(),
                        os: "linux".into(),
                        arch: "x86_64".into(),
                    },
                }],
                tools: None,
            })
        }
    }

    let day = Arc::new(AtomicUsize::new(10));
    let observations = Arc::new(AtomicUsize::new(0));
    let day_for_tool = day.clone();
    let swap = ash_core::define_tool(
        "swap",
        "change the environment snapshot",
        move |_, (): ()| {
            day_for_tool.store(11, Ordering::SeqCst);
            async { Ok::<_, ToolError>("changed") }
        },
    )
    .unwrap();
    let noop_calls = Arc::new(AtomicUsize::new(0));
    let calls_for_tool = noop_calls.clone();
    let noop = ash_core::define_tool("noop", "keep the environment snapshot", move |_, (): ()| {
        calls_for_tool.fetch_add(1, Ordering::SeqCst);
        async { Ok::<_, ToolError>("unchanged") }
    })
    .unwrap();
    let agent = Agent::new(ash_core::ModelId::new("test"), vec![swap, noop]).with_extensions(vec![
        Arc::new(EnvironmentSnapshot {
            day: day.clone(),
            observations: observations.clone(),
        }),
    ]);
    let call = |name: &str| ModelEvent::ToolCall {
        id: ash_core::ToolCallId::new(),
        name: name.into(),
        arguments: "null".into(),
    };
    let model = Arc::new(Scripted {
        responses: Mutex::new(VecDeque::from([
            vec![call("swap")],
            vec![call("noop")],
            vec![ModelEvent::Text("done".into())],
        ])),
        ..Default::default()
    });
    let (outcome, parts) = prepared_execution(model.clone(), agent, false).await;
    assert_eq!(outcome.result, TurnResult::Stopped(StopReason::EndTurn));
    assert_eq!(day.load(Ordering::SeqCst), 11);
    assert_eq!(noop_calls.load(Ordering::SeqCst), 1);
    assert_eq!(observations.load(Ordering::SeqCst), 4);
    let updates = parts
        .iter()
        .filter_map(|part| match &part.body {
            PartBody::Output(ash_core::ItemBody::Context { update }) => Some(update),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(updates.len(), 1);
    assert!(matches!(
        &updates[0].update,
        ash_core::ContextUpdate::Environment { environment } if environment.date == "2026-11-11"
    ));
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let system = requests[0].system.as_ref().unwrap();
    assert!(system.contains("<current_date>2026-11-10</current_date>"));
    assert!(!system.contains("2026-11-11"));
    for request in requests.iter() {
        assert_eq!(request.system.as_ref(), Some(system));
        assert!(request.context.history().is_empty());
        assert_eq!(request.context.current().unwrap().0.text(), "input");
    }
    assert!(requests[0].context.current().unwrap().1.is_empty());
    assert!(matches!(
        requests[1].context.current().unwrap().1.last().map(|item| item.as_ref()),
        Some(ash_core::ModelItem::Context(update)) if update == updates[0]
    ));
    for request in &requests[1..] {
        let projected_updates = request
            .context
            .current()
            .unwrap()
            .1
            .iter()
            .filter_map(|item| match item.as_ref() {
                ash_core::ModelItem::Context(update) => Some(update),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(projected_updates, updates);
    }
    assert!(parts
        .iter()
        .filter_map(Part::tool_call)
        .all(|call| call.result.is_ok()));
}

#[tokio::test]
async fn mcp_refresh_replaces_executor_without_changing_tool_prefix_or_continuations() {
    for change_definition in [false, true] {
        let revision = Arc::new(AtomicUsize::new(0));
        let effect = Arc::new(AtomicUsize::new(0));
        let revision_for_tool = revision.clone();
        let swap = ash_core::define_tool("swap", "refresh resources", move |_, (): ()| {
            revision_for_tool.store(1, Ordering::SeqCst);
            async { Ok::<_, ToolError>("refreshed") }
        })
        .unwrap();
        let agent =
            Agent::new(ash_core::ModelId::new("test"), vec![swap]).with_extensions(vec![Arc::new(
                RefreshedTools {
                    revision,
                    effect: effect.clone(),
                    change_definition,
                },
            )]);
        let call = |name: &str| ModelEvent::ToolCall {
            id: ash_core::ToolCallId::new(),
            name: name.into(),
            arguments: "null".into(),
        };
        let model = Arc::new(Scripted {
            responses: Mutex::new(VecDeque::from([
                vec![
                    ModelEvent::Continuation(ash_core::Continuation {
                        tools_hash: None,
                        protocol: "test".into(),
                        model: "test".into(),
                        data: serde_json::json!({"opaque":true}),
                    }),
                    call("swap"),
                ],
                vec![ModelEvent::ToolCall {
                    id: ash_core::ToolCallId::new(),
                    name: "mcp_call".into(),
                    arguments: serde_json::json!({"name":"remote","arguments":{}}).to_string(),
                }],
                vec![ModelEvent::Text("done".into())],
            ])),
            requests: Mutex::new(Vec::new()),
            compact_after_output: false,
        });
        let (outcome, parts) = prepared_execution(model.clone(), agent, false).await;
        assert_eq!(outcome.result, TurnResult::Stopped(StopReason::EndTurn));
        assert_eq!(
            effect.load(Ordering::SeqCst),
            2,
            "must invoke the new handle even with no context diff"
        );
        assert_eq!(
            parts
                .iter()
                .filter(|part| matches!(
                    part.body,
                    PartBody::Output(ash_core::ItemBody::ContextBaseline { .. })
                ))
                .count(),
            1
        );
        assert!(!parts.iter().any(|part| matches!(
            part.body,
            PartBody::Output(ash_core::ItemBody::Context { .. })
        )));
        let requests = model.requests.lock().unwrap();
        let has_continuation = requests[1]
            .context
            .current()
            .unwrap()
            .1
            .iter()
            .any(|item| matches!(item.as_ref(), ash_core::ModelItem::Continuation(_)));
        assert!(has_continuation);
        assert_eq!(requests[0].tools, requests[1].tools);
        assert_eq!(requests[1].tools, requests[2].tools);
        assert!(!requests[0].tools.iter().any(|tool| tool.name == "remote"));
    }
}
#[tokio::test]
async fn preparation_rejects_unknown_profile_tools_without_extensions_before_calling_the_model() {
    let agent = Agent::new(ash_core::ModelId::new("test"), vec![])
        .configure(&crate::AgentConfig::new(
            ash_core::ModelId::new("test"),
            Some(
                crate::Profile::parse(
                    "custom",
                    "---\ndescription: custom\ntools: missing\n---\nbody",
                )
                .unwrap(),
            ),
            None,
        ))
        .unwrap();
    let model = Arc::new(Scripted {
        responses: Mutex::new(VecDeque::new()),
        requests: Mutex::new(Vec::new()),
        compact_after_output: false,
    });
    let (outcome, parts) = prepared_execution(model.clone(), agent, false).await;
    assert!(matches!(outcome.result, TurnResult::Failed(error) if error.contains("missing")));
    assert!(parts.is_empty());
    assert!(model.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn rejected_context_commit_prevents_any_model_request_or_candidate_effect() {
    let effect = Arc::new(AtomicUsize::new(0));
    let agent = Agent::new(ash_core::ModelId::new("test"), vec![]).with_extensions(vec![Arc::new(
        RefreshedTools {
            revision: Arc::new(AtomicUsize::new(0)),
            effect: effect.clone(),
            change_definition: false,
        },
    )]);
    let model = Arc::new(Scripted {
        responses: Mutex::new(VecDeque::new()),
        requests: Mutex::new(Vec::new()),
        compact_after_output: false,
    });
    let (outcome, parts) = prepared_execution(model.clone(), agent, true).await;
    assert!(matches!(outcome.result, TurnResult::Failed(_)));
    assert!(parts.is_empty());
    assert!(model.requests.lock().unwrap().is_empty());
    assert_eq!(effect.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn first_model_projection_requires_one_host_acknowledgement_before_streaming() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Counted(Arc<AtomicUsize>);
    impl ModelClient for Counted {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text("confirmed".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }
    for outcome in 0..3 {
        let reject = outcome == 1;
        let cancel = outcome == 2;
        let cancellation = CancellationToken::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let (sender, mut receiver) = test_channel(16);
        let message = TurnId::new();
        let run = run_with_failure(
            Arc::new(Counted(calls.clone())),
            Agent::new(ash_core::ModelId::new("test"), vec![]),
            ExecutionContext {
                model: ModelContext::default().with_current(Input::user("input"), vec![]),
                compaction: None,
            },
            Execution {
                session_id: SessionId::new(),
                kind: MessageKind::Normal,
                committer: Committer::new(message, sender.clone()),
                events: Events::new(message, "test".into(), sender),
                cancellation: cancellation.clone(),
                limits: Limits {
                    models: Arc::new(Semaphore::new(1)),
                },
            },
        );
        let serve = async {
            let mut acknowledgements = 0;
            while let Some(event) = receiver.receiver.recv().await {
                match event {
                    EngineEvent::AcceptInput { turn_id, reply } => {
                        assert_eq!(uuid::Uuid::from(turn_id), uuid::Uuid::from(message));
                        assert_eq!(
                            calls.load(Ordering::SeqCst),
                            0,
                            "streaming may not precede the host's transaction"
                        );
                        acknowledgements += 1;
                        if cancel {
                            cancellation.cancel();
                            drop(reply);
                        } else {
                            reply
                                .send(if reject {
                                    Err(AppError::Conflict.into())
                                } else {
                                    Ok(())
                                })
                                .unwrap();
                        }
                    }
                    event => {
                        if let Some(TestEvent::Commit(request)) = receiver.handle(event) {
                            request.reply.send(Ok(request.parts.into())).unwrap();
                        }
                    }
                }
            }
            acknowledgements
        };
        let (report, acknowledgements) =
            tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(run, serve) })
                .await
                .unwrap();
        assert_eq!(acknowledgements, 1);
        assert_eq!(calls.load(Ordering::SeqCst), usize::from(outcome == 0));
        assert_eq!(report.stats.attempts, u64::from(outcome == 0));
        if cancel {
            assert!(matches!(report.error, Some(AshError::Cancelled)));
            assert_eq!(report.outcome.result, TurnResult::Cancelled);
        } else if reject {
            assert!(matches!(
                report.error,
                Some(AshError::App(AppError::Conflict))
            ));
            assert!(matches!(report.outcome.result, TurnResult::Failed(_)));
        } else {
            assert!(report.error.is_none());
            assert_eq!(
                report.outcome.result,
                TurnResult::Stopped(StopReason::EndTurn)
            );
        }
    }
}
#[tokio::test]
async fn prequeued_supplements_are_confirmed_after_initial_acceptance_and_enter_the_first_request()
{
    struct Requests(Arc<Mutex<Vec<ModelContext>>>);
    impl ModelClient for Requests {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let mut contexts = self.0.lock().unwrap();
            contexts.push(request.context);
            assert_eq!(
                contexts.len(),
                1,
                "prequeued inputs belong in the first request"
            );
            let text = "first response";
            Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text(text.into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }
    let contexts = Arc::new(Mutex::new(Vec::new()));
    let (sender, mut receiver) = test_channel(32);
    let message = TurnId::new();
    let supplement_ids = [ItemId::new(), ItemId::new()];
    let receipt = PartId::new();
    let run = run_with_failure(
        Arc::new(Requests(contexts.clone())),
        Agent::new(ash_core::ModelId::new("test"), vec![]),
        ExecutionContext {
            model: ModelContext::default().with_current(Input::user("primary input"), vec![]),
            compaction: None,
        },
        Execution {
            session_id: SessionId::new(),
            kind: MessageKind::Normal,
            committer: Committer::new(message, sender.clone()),
            events: Events::new(message, "test".into(), sender).with_inbox(),
            cancellation: CancellationToken::new(),
            limits: Limits {
                models: Arc::new(Semaphore::new(1)),
            },
        },
    );
    let serve = async {
        let mut accepted = false;
        let mut acknowledgements = 0;
        let mut supplied = false;
        let mut consumed = Vec::new();
        let mut closed = false;
        while let Some(event) = receiver.receiver.recv().await {
            match event {
                EngineEvent::AcceptInput { reply, .. } => {
                    assert!(!accepted);
                    accepted = true;
                    acknowledgements += 1;
                    reply.send(Ok(())).unwrap();
                }
                EngineEvent::Inbox { reply, .. } => {
                    assert!(
                        !supplied,
                        "final response must close without polling for late reports"
                    );
                    let batch = if supplied {
                        None
                    } else {
                        supplied = true;
                        Some(InputBatch {
                            part_id: receipt,
                            inputs: supplement_ids
                                .iter()
                                .enumerate()
                                .map(|(index, id)| InboxInput {
                                    id: *id,
                                    content: Arc::new(Input::user(format!("supplement {index}"))),
                                })
                                .collect(),
                        })
                    };
                    assert!(reply.send(Ok(batch)).is_ok());
                }
                EngineEvent::CloseInbox { reply, .. } => {
                    assert_eq!(consumed, supplement_ids);
                    assert_eq!(
                        contexts.lock().unwrap().len(),
                        1,
                        "prequeued supplements must already be in the first request"
                    );
                    closed = true;
                    reply.send(Ok(())).unwrap();
                }
                event => {
                    if let Some(TestEvent::Commit(request)) = receiver.handle(event) {
                        let batch = request.parts.iter().find_map(|part| match &part.body {
                            PartBody::Received { input_ids } => Some((part.id, input_ids.clone())),
                            _ => None,
                        });
                        // The target store rejects supplemental consumption before
                        // its initial checkpoint. Baseline commits cannot satisfy it.
                        if batch.is_some() && !accepted {
                            request.reply.send(Err(AppError::Conflict.into())).unwrap();
                        } else {
                            if let Some((id, input_ids)) = batch {
                                assert_eq!(id, receipt);
                                assert!(
                                    consumed.is_empty(),
                                    "canonical supplements may be consumed only once"
                                );
                                consumed = input_ids;
                            }
                            request.reply.send(Ok(request.parts.into())).unwrap();
                        }
                    }
                }
            }
        }
        assert!(closed);
        acknowledgements
    };
    let (report, acknowledgements) =
        tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(run, serve) })
            .await
            .unwrap();
    assert_eq!(acknowledgements, 1);
    assert!(report.error.is_none(), "{:?}", report.error);
    assert_eq!(
        report.outcome.result,
        TurnResult::Stopped(StopReason::EndTurn)
    );
    assert_eq!(report.stats.attempts, 1);
    assert_eq!(
        report.stats.capacity_requests, 1,
        "the retained permit must not be acquired twice"
    );
    let contexts = contexts.lock().unwrap();
    assert_eq!(contexts.len(), 1);
    let received: Vec<_> = contexts[0]
        .current()
        .unwrap()
        .1
        .iter()
        .filter_map(|item| match item.as_ref() {
            ash_core::ModelItem::Input(input) => Some(input.text()),
            _ => None,
        })
        .collect();
    assert_eq!(received, ["supplement 0", "supplement 1"]);
}
