use ash_agent::{
    engine::Limits,
    memory::{self, RunRequest, TemporaryBody},
    Agent,
};
use ash_core::{
    define_tool, AppError, AshError, CancellationToken, Input, ModelClient, ModelContext,
    ModelEvent, ModelRequest, ModelStream, ModelUsage, PartBody, ProtocolError, StopReason,
    ToolCallId, ToolContext, ToolError, ToolOutput, ToolProgress, TurnResult,
};
use serde_json::Value;
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::{Notify, Semaphore};

fn request() -> RunRequest {
    RunRequest::new(
        ModelContext::default().with_current(Input::from("test input"), vec![]),
        CancellationToken::new(),
        Limits {
            models: Arc::new(Semaphore::new(1)),
        },
    )
}
async fn wait(handle: &mut memory::RunHandle) -> memory::RunResult {
    tokio::time::timeout(Duration::from_secs(3), handle.wait())
        .await
        .unwrap()
        .unwrap()
}

struct Roundtrip(AtomicUsize);
impl ModelClient for Roundtrip {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let event = if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            assert_eq!(request.context.current().unwrap().0.text(), "test input");
            ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: "echo".into(),
                arguments: "{}".into(),
            }
        } else {
            assert!(request.context.current().unwrap().1.iter().any(|item| matches!(item.as_ref(), ash_core::ModelItem::ToolCall(call) if call.result.is_ok())));
            ModelEvent::Text("finished".into())
        };
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Usage(ModelUsage {
                input_tokens: Some(20),
                output_tokens: Some(3),
                complete: true,
                ..Default::default()
            })),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}
async fn echo(_: ToolContext, _: Value) -> Result<ToolOutput, ToolError> {
    Ok("tool fact".into())
}

#[tokio::test]
async fn public_run_confirms_tool_facts_final_text_and_cumulative_usage_without_observation() {
    let (mut handle, observer) = memory::run(
        Arc::new(Roundtrip(AtomicUsize::new(0))),
        Agent::new(
            ash_core::ModelId::new("mock"),
            vec![define_tool("echo", "echo", echo).unwrap()],
        ),
        request(),
    )
    .unwrap();
    drop(observer);
    let result = wait(&mut handle).await;
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(
        result.outcome.result,
        TurnResult::Stopped(StopReason::EndTurn)
    );
    assert_eq!(
        (
            result.outcome.usage.input_tokens,
            result.outcome.usage.output_tokens
        ),
        (40, 6)
    );
    assert!(result
        .parts
        .iter()
        .any(|part| part.body.text() == Some("finished")));
    assert!(result.parts.iter().any(|part| matches!(&part.body, PartBody::Output(ash_core::ItemBody::Tool { progress: ToolProgress::Finished { result: Ok(output), .. }, .. }) if output.text == "tool fact")));
}

#[tokio::test]
async fn supplied_turn_id_reaches_extensions_tools_and_outcome() {
    struct Observe(Arc<std::sync::Mutex<Vec<ash_core::TurnId>>>);

    #[async_trait::async_trait]
    impl ash_core::Extension for Observe {
        fn id(&self) -> &str {
            "identity"
        }

        async fn prepare(
            &self,
            context: &ash_core::PrepareContext<'_>,
        ) -> Result<ash_core::PrepareOutput, AshError> {
            self.0.lock().unwrap().push(context.turn_id);
            Ok(ash_core::PrepareOutput::default())
        }
    }

    let prepared = Arc::new(std::sync::Mutex::new(Vec::new()));
    let executed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = executed.clone();
    let tool = define_tool("echo", "echo", move |context: ToolContext, _: Value| {
        seen.lock().unwrap().push(context.turn_id);
        async { Ok::<ToolOutput, ToolError>("tool fact".into()) }
    })
    .unwrap();
    let request = request();
    let turn_id = request.turn_id;
    let (mut handle, _) = memory::run(
        Arc::new(Roundtrip(AtomicUsize::new(0))),
        Agent::new(ash_core::ModelId::new("mock"), vec![tool])
            .with_extensions(vec![Arc::new(Observe(prepared.clone()))]),
        request,
    )
    .unwrap();
    let result = wait(&mut handle).await;
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(result.outcome.turn_id, turn_id);
    assert!(!prepared.lock().unwrap().is_empty());
    assert!(prepared.lock().unwrap().iter().all(|id| *id == turn_id));
    assert_eq!(*executed.lock().unwrap(), vec![turn_id]);
}

struct Pending {
    started: Arc<Notify>,
    dropped: Arc<AtomicUsize>,
}
struct StreamDrop(Arc<AtomicUsize>);
impl Drop for StreamDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
impl ModelClient for Pending {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.started.notify_one();
        let guard = StreamDrop(self.dropped.clone());
        Ok(Box::pin(futures::stream::once(async move {
            let _guard = guard;
            std::future::pending().await
        })))
    }
}

#[tokio::test]
async fn cancel_drops_pending_model_and_releases_model_permit() {
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicUsize::new(0));
    let request = request();
    let models = request.limits.models.clone();
    let (mut handle, _) = memory::run(
        Arc::new(Pending {
            started: started.clone(),
            dropped: dropped.clone(),
        }),
        Agent::new(ash_core::ModelId::new("mock"), vec![]),
        request,
    )
    .unwrap();
    started.notified().await;
    handle.cancel();
    let result = wait(&mut handle).await;
    assert_eq!(result.outcome.result, TurnResult::Cancelled);
    assert!(matches!(result.error, Some(AshError::Cancelled)));
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    assert_eq!(models.available_permits(), 1);
}

#[tokio::test]
async fn closing_host_ends_pending_execution_with_typed_host_failure() {
    let started = Arc::new(Notify::new());
    let (mut handle, _) = memory::run(
        Arc::new(Pending {
            started: started.clone(),
            dropped: Arc::new(AtomicUsize::new(0)),
        }),
        Agent::new(ash_core::ModelId::new("mock"), vec![]),
        request(),
    )
    .unwrap();
    started.notified().await;
    handle.close_host();
    let result = wait(&mut handle).await;
    assert!(matches!(
        result.error,
        Some(AshError::App(AppError::StorageUnavailable))
    ));
    assert!(!result.parts.is_empty());
}

struct WaitTool {
    started: Arc<Notify>,
    dropped: Arc<AtomicUsize>,
}
#[async_trait::async_trait]
impl ash_core::Tool for WaitTool {
    fn name(&self) -> &str {
        "echo"
    }
    fn description(&self) -> &str {
        "wait"
    }
    fn parameters_schema(&self) -> Value {
        serde_json::json!({"type":"object"})
    }
    async fn execute(&self, _: ToolContext, _: Value) -> Result<ToolOutput, ToolError> {
        let _guard = StreamDrop(self.dropped.clone());
        self.started.notify_one();
        std::future::pending().await
    }
}
#[tokio::test]
async fn cancel_waits_for_tool_cleanup_and_keeps_confirmed_cancelled_tool_fact() {
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicUsize::new(0));
    let request = request();
    let (mut handle, _) = memory::run(
        Arc::new(Roundtrip(AtomicUsize::new(0))),
        Agent::new(
            ash_core::ModelId::new("mock"),
            vec![Arc::new(WaitTool {
                started: started.clone(),
                dropped: dropped.clone(),
            })],
        ),
        request,
    )
    .unwrap();
    started.notified().await;
    handle.cancel();
    let result = wait(&mut handle).await;
    assert_eq!(result.outcome.result, TurnResult::Cancelled);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    assert!(result.parts.iter().any(|part| matches!(
        &part.body,
        PartBody::Output(ash_core::ItemBody::Tool {
            progress: ToolProgress::Finished { result: Err(_), .. },
            ..
        })
    )));
}

struct Large {
    calls: Arc<AtomicUsize>,
    finished: bool,
}
impl ModelClient for Large {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let stream =
            futures::stream::iter((0..140).map(|_| Ok(ModelEvent::Text("界".repeat(200)))));
        let tail: ModelStream = if self.finished {
            Box::pin(futures::stream::iter([Ok(ModelEvent::Stop(
                StopReason::EndTurn,
            ))]))
        } else {
            Box::pin(futures::stream::pending())
        };
        Ok(Box::pin(futures::StreamExt::chain(stream, tail)))
    }
}
#[tokio::test]
async fn slow_observer_keeps_bounded_preview_but_result_keeps_full_confirmed_text() {
    let (mut handle, observer) = memory::run(
        Arc::new(Large {
            calls: Arc::new(AtomicUsize::new(0)),
            finished: true,
        }),
        Agent::new(ash_core::ModelId::new("mock"), vec![]),
        request(),
    )
    .unwrap();
    let result = wait(&mut handle).await;
    assert!(observer.snapshot().temporary.is_empty());
    assert!(result
        .parts
        .iter()
        .any(|part| part.body.text().is_some_and(|text| text.len() == 84_000)));
}
#[tokio::test]
async fn temporary_text_preview_is_utf8_bounded_and_never_confirmed() {
    let (mut handle, mut observer) = memory::run(
        Arc::new(Large {
            calls: Arc::new(AtomicUsize::new(0)),
            finished: false,
        }),
        Agent::new(ash_core::ModelId::new("mock"), vec![]),
        request(),
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let snapshot = observer.next().await.unwrap();
            if snapshot.preview_truncated {
                assert_eq!(snapshot.confirmed_parts, 1); // baseline only
                let bytes: usize = snapshot
                    .temporary
                    .iter()
                    .map(|part| match &part.body {
                        TemporaryBody::Text(text) => text.len(),
                        _ => 0,
                    })
                    .sum();
                assert!(bytes <= 64 * 1024);
                break;
            }
        }
    })
    .await
    .unwrap();
    handle.cancel();
    let result = wait(&mut handle).await;
    assert!(!result.parts.iter().any(|part| part.body.text().is_some()));
    let snapshot = observer.snapshot();
    assert!(snapshot.temporary.is_empty());
    assert_eq!(snapshot.confirmed_parts, result.parts.len());
    assert_eq!(snapshot.usage, result.outcome.usage);
    assert!(observer.next().await.unwrap().temporary.is_empty());
    assert!(observer.next().await.is_none());
}

struct Broken;
impl ModelClient for Broken {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        Err(ProtocolError::Auth {
            message: "denied".into(),
        })
    }
}
#[tokio::test]
async fn failure_retains_matchable_protocol_error() {
    let (mut handle, _) = memory::run(
        Arc::new(Broken),
        Agent::new(ash_core::ModelId::new("mock"), vec![]),
        request(),
    )
    .unwrap();
    assert!(matches!(
        wait(&mut handle).await.error,
        Some(AshError::Protocol(ProtocolError::Auth { .. }))
    ));
}
#[tokio::test]
async fn missing_initial_input_is_rejected_before_spawning() {
    let mut request = request();
    request.context = ModelContext::default();
    assert!(matches!(
        memory::run(
            Arc::new(Broken),
            Agent::new(ash_core::ModelId::new("mock"), vec![]),
            request
        ),
        Err(AshError::Config(_))
    ));
}

#[tokio::test]
async fn rejected_confirmation_retains_typed_failure_and_stops_before_requesting_model() {
    use ash_agent::engine::{self, Committer, EngineEvent, Events, Execution, ExecutionContext};
    let (sender, mut receiver) = engine::channel(4);
    let request = request();
    let execution = Execution {
        session_id: request.session_id,
        kind: ash_core::MessageKind::Normal,
        committer: Committer::new(request.turn_id, sender.clone()),
        events: Events::new(request.turn_id, "test".into(), sender),
        cancellation: request.cancellation,
        limits: request.limits,
    };
    let model = Arc::new(Large {
        calls: Arc::new(AtomicUsize::new(0)),
        finished: true,
    });
    let calls = model.calls.clone();
    let run = engine::run_with_failure(
        model,
        Agent::new(ash_core::ModelId::new("mock"), vec![]),
        ExecutionContext {
            model: request.context,
            compaction: None,
        },
        execution,
    );
    let host = async move {
        assert!(matches!(
            receiver.recv().await,
            Some(EngineEvent::Stage { .. })
        ));
        let Some(EngineEvent::Commit(commit)) = receiver.recv().await else {
            panic!("missing commit")
        };
        commit.reply.send(Err(AppError::Conflict.into())).unwrap();
        assert!(receiver.recv().await.is_none());
    };
    let (result, ()) = tokio::join!(run, host);
    assert!(matches!(
        result.error,
        Some(AshError::App(AppError::Conflict))
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn dropping_run_handle_cancels_but_dropping_observer_does_not() {
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicUsize::new(0));
    let (handle, observer) = memory::run(
        Arc::new(Pending {
            started: started.clone(),
            dropped: dropped.clone(),
        }),
        Agent::new(ash_core::ModelId::new("mock"), vec![]),
        request(),
    )
    .unwrap();
    drop(observer);
    started.notified().await;
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    drop(handle);
    tokio::time::timeout(Duration::from_secs(3), async {
        while dropped.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

struct Events(Vec<ModelEvent>);
impl ModelClient for Events {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        Ok(Box::pin(futures::stream::iter(
            self.0.clone().into_iter().map(Ok),
        )))
    }
}

#[tokio::test]
async fn yielding_tool_confirms_its_fact_without_another_model_request() {
    async fn yield_output(_: ToolContext, _: Value) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput {
            text: "yield fact".into(),
            control: ash_core::LoopControl::Yield,
            ..Default::default()
        })
    }
    let model = Arc::new(Roundtrip(AtomicUsize::new(0)));
    let (mut handle, _) = memory::run(
        model.clone(),
        Agent::new(
            ash_core::ModelId::new("mock"),
            vec![define_tool("echo", "yield", yield_output).unwrap()],
        ),
        request(),
    )
    .unwrap();
    let result = wait(&mut handle).await;
    assert_eq!(result.outcome.result, TurnResult::Yielded);
    assert!(result.error.is_none());
    assert_eq!(model.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn tool_business_failure_is_confirmed_and_does_not_fail_the_run() {
    async fn failure(_: ToolContext, _: Value) -> Result<ToolOutput, ToolError> {
        Err(ToolError::Execution("tool failure".into()))
    }
    let model = Events(vec![
        ModelEvent::ToolCall {
            id: ToolCallId::new(),
            name: "echo".into(),
            arguments: "{}".into(),
        },
        ModelEvent::Stop(StopReason::EndTurn),
    ]);
    struct Recover(AtomicUsize, Events);
    impl ModelClient for Recover {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                self.1.stream(request)
            } else {
                Events(vec![
                    ModelEvent::Text("recovered".into()),
                    ModelEvent::Stop(StopReason::EndTurn),
                ])
                .stream(request)
            }
        }
    }
    let (mut handle, _) = memory::run(
        Arc::new(Recover(AtomicUsize::new(0), model)),
        Agent::new(
            ash_core::ModelId::new("mock"),
            vec![define_tool("echo", "fail", failure).unwrap()],
        ),
        request(),
    )
    .unwrap();
    let result = wait(&mut handle).await;
    assert_eq!(
        result.outcome.result,
        TurnResult::Stopped(StopReason::EndTurn)
    );
    assert!(result.error.is_none());
    assert!(result.parts.iter().any(|part| matches!(
        &part.body,
        PartBody::Output(ash_core::ItemBody::Tool {
            progress: ToolProgress::Finished { result: Err(_), .. },
            ..
        })
    )));
}

#[tokio::test]
async fn non_retryable_failure_revokes_observed_partial_text_before_observer_ends() {
    struct PartialFailure(Arc<Notify>);
    impl ModelClient for PartialFailure {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let fail = self.0.clone();
            let partial = futures::stream::iter([
                Ok(ModelEvent::Text("unconfirmed".into())),
                Ok(ModelEvent::Usage(ModelUsage {
                    input_tokens: Some(7),
                    output_tokens: Some(2),
                    ..Default::default()
                })),
            ]);
            let failure = futures::stream::once(async move {
                fail.notified().await;
                Err(ProtocolError::Auth {
                    message: "denied mid-stream".into(),
                })
            });
            Ok(Box::pin(futures::StreamExt::chain(partial, failure)))
        }
    }
    let fail = Arc::new(Notify::new());
    let (mut handle, mut observer) = memory::run(
        Arc::new(PartialFailure(fail.clone())),
        Agent::new(ash_core::ModelId::new("mock"), vec![]),
        request(),
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !observer
            .next()
            .await
            .unwrap()
            .temporary
            .iter()
            .any(|part| matches!(&part.body, TemporaryBody::Text(text) if text == "unconfirmed"))
        {
        }
    })
    .await
    .unwrap();
    fail.notify_one();
    let result = wait(&mut handle).await;
    assert!(matches!(
        result.error,
        Some(AshError::Protocol(ProtocolError::Auth { .. }))
    ));
    assert!(!result.parts.iter().any(|part| part.body.text().is_some()));
    let snapshot = observer.snapshot();
    assert!(snapshot.temporary.is_empty());
    assert_eq!(snapshot.confirmed_parts, result.parts.len());
    assert_eq!(snapshot.usage, result.outcome.usage);
    assert_eq!(
        (snapshot.usage.input_tokens, snapshot.usage.output_tokens),
        (7, 2)
    );
    assert!(observer.next().await.unwrap().temporary.is_empty());
    assert!(observer.next().await.is_none());
}

#[tokio::test]
async fn inspect_rejection_retains_host_error_and_usage_without_confirming_response_or_retrying() {
    use ash_agent::engine::{
        self, Committer, EngineEvent, Events as EngineEvents, Execution, ExecutionContext,
    };
    struct TextResponse(Arc<AtomicUsize>);
    impl ModelClient for TextResponse {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Events(vec![
                ModelEvent::Text("unconfirmed response".into()),
                ModelEvent::Usage(ModelUsage {
                    input_tokens: Some(5),
                    output_tokens: Some(3),
                    ..Default::default()
                }),
                ModelEvent::Stop(StopReason::EndTurn),
            ])
            .stream(request)
        }
    }
    for failure in [AppError::Conflict, AppError::StorageUnavailable] {
        let (sender, mut receiver) = engine::channel(16);
        let request = request();
        let execution = Execution {
            session_id: request.session_id,
            kind: ash_core::MessageKind::Normal,
            committer: Committer::new(request.turn_id, sender.clone()),
            events: EngineEvents::new(request.turn_id, "test".into(), sender),
            cancellation: request.cancellation,
            limits: request.limits,
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let run = engine::run_with_failure(
            Arc::new(TextResponse(calls.clone())),
            Agent::new(ash_core::ModelId::new("mock"), vec![]),
            ExecutionContext {
                model: request.context,
                compaction: None,
            },
            execution,
        );
        let host = async move {
            let Some(EngineEvent::Stage { parts, .. }) = receiver.recv().await else {
                panic!("missing baseline stage")
            };
            let Some(EngineEvent::Commit(commit)) = receiver.recv().await else {
                panic!("missing baseline commit")
            };
            assert_eq!(parts.len(), 1);
            assert!(matches!(
                parts[0].body,
                PartBody::Output(ash_core::ItemBody::ContextBaseline { .. })
            ));
            commit.reply.send(Ok(parts)).unwrap();
            let mut inspected = false;
            while let Some(event) = receiver.recv().await {
                match event {
                    EngineEvent::AcceptInput { reply, .. } => {
                        reply.send(Ok(())).unwrap();
                    }
                    EngineEvent::Change { .. } => {}
                    EngineEvent::Inspect { reply, .. } if !inspected => {
                        inspected = true;
                        reply.send(Err(failure.into())).unwrap();
                    }
                    EngineEvent::Inspect { .. }
                    | EngineEvent::Script { .. }
                    | EngineEvent::Inbox { .. }
                    | EngineEvent::Retry { .. }
                    | EngineEvent::CloseInbox { .. }
                    | EngineEvent::Stage { .. }
                    | EngineEvent::Commit(_)
                    | EngineEvent::Tool { .. } => panic!(
                        "response must not be confirmed or retried after inspection rejection"
                    ),
                }
            }
            assert!(inspected);
        };
        let (report, ()) =
            tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(run, host) })
                .await
                .unwrap();
        assert!(matches!(report.error, Some(AshError::App(error)) if error == failure));
        assert_eq!(
            (
                report.outcome.usage.input_tokens,
                report.outcome.usage.output_tokens
            ),
            (5, 3)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn memory_scripts_deliver_notifications_and_background_outputs_once() {
    struct Script(AtomicUsize);
    impl ModelClient for Script {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let step = self.0.fetch_add(1, Ordering::SeqCst);
            let event = if step == 0 {
                ModelEvent::ToolCall {
                    id: ToolCallId::new(),
                    name: "exec".into(),
                    arguments: serde_json::json!({"code": r#"
                        notify("starting")
                        background(async () => text((await tools.echo({})).text))
                        text("scheduled")
                    "#})
                    .to_string(),
                }
            } else {
                let (_, items) = request.context.current().unwrap();
                let inputs: Vec<_> = items
                    .iter()
                    .filter_map(|item| match item.as_ref() {
                        ash_core::ModelItem::Input(input) => Some(input.text()),
                        _ => None,
                    })
                    .collect();
                assert!(inputs[0].contains("starting"));
                assert!(inputs[0].contains("script parent_tool_id"));
                if inputs.len() > 1 {
                    assert_eq!(inputs.len(), 2);
                    assert!(inputs[1].contains("tool fact"));
                    ModelEvent::Text("received".into())
                } else {
                    ModelEvent::Text("foreground".into())
                }
            };
            Ok(Box::pin(futures::stream::iter([
                Ok(event),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }
    let agent = Agent::new(
        ash_core::ModelId::new("mock"),
        vec![define_tool("echo", "echo", echo).unwrap()],
    )
    .with_tool_mode(ash_agent::ToolMode::CodeModeOnly);
    let (mut handle, _) =
        memory::run(Arc::new(Script(AtomicUsize::new(0))), agent, request()).unwrap();
    let result = wait(&mut handle).await;
    assert!(result.error.is_none(), "{:?}", result.error);
    assert!(result
        .parts
        .iter()
        .any(|part| part.body.text() == Some("received")));
    assert_eq!(
        result
            .parts
            .iter()
            .filter(|part| part.parent_tool_id.is_some())
            .count(),
        1
    );
}
