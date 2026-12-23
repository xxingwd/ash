use super::*;
use ash_core::{ModelItem, ToolCallId};

fn args(slot: u64) -> Value {
    json!({"slot":slot,"a":slot,"b":17,"label":format!("{slot}-DETAIL_ONLY-{}", "核🙂".repeat(400))})
}

fn result(slot: u64) -> String {
    format!("{}: {}", slot + 17, args(slot)["label"].as_str().unwrap())
}

fn check_batch(items: &[Arc<ModelItem>]) {
    for (index, slot) in [1, 2].into_iter().enumerate() {
        let call = items[index].tool_call().unwrap();
        assert_eq!(call.id, ToolCallId::from_provider(format!("sum-{slot}")));
        assert_eq!(call.name, "add");
        assert_eq!(call.arguments, args(slot));
        assert_eq!(call.result.as_ref().unwrap().text, result(slot));
    }
    assert_eq!(items[2].as_ref(), &ModelItem::ResponseEnd);
}

struct BatchModel;
impl ModelClient for BatchModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, current) = request.context.current().unwrap();
        let events = if input == &mixed_input() {
            assert!(request.context.history().is_empty());
            if current.is_empty() {
                [1, 2]
                    .into_iter()
                    .map(|slot| ModelEvent::ToolCall {
                        id: ToolCallId::from_provider(format!("sum-{slot}")),
                        name: "add".into(),
                        arguments: args(slot).to_string(),
                    })
                    .collect::<Vec<_>>()
            } else {
                assert_eq!(current.len(), 3);
                check_batch(current);
                vec![ModelEvent::Text("The sums are 18 and 19.".into())]
            }
        } else {
            assert_eq!(input, &ash_core::Input::user("recall the sums"));
            assert!(current.is_empty());
            let [(input, prior)] = request.context.history() else {
                panic!("one accepted exchange expected")
            };
            assert_eq!(input.as_ref(), &mixed_input());
            assert_eq!(prior.len(), 5);
            check_batch(prior);
            assert_eq!(
                prior[3].as_ref(),
                &ModelItem::Text("The sums are 18 and 19.".into())
            );
            assert_eq!(prior[4].as_ref(), &ModelItem::ResponseEnd);
            vec![ModelEvent::Text("Recalled both.".into())]
        };
        Ok(Box::pin(stream::iter(
            events
                .into_iter()
                .chain([ModelEvent::Stop(StopReason::EndTurn)])
                .map(Ok),
        )))
    }
}

#[tokio::test]
async fn parallel_results_confirm_in_call_order_and_replay_without_rerunning() {
    let gates = [Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0))];
    let completes = [Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0))];
    let (app, project) = App::parallel_arithmetic_fixture(
        Arc::new(BatchModel),
        gates.clone(),
        Some(completes.clone()),
    )
    .await
    .unwrap();
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let app = Arc::new(app);
    let (watch, mut out) = connection(app.clone());
    let (reader, mut reads) = connection(app.clone());
    initialize(&watch, &mut out).await;
    initialize(&reader, &mut reads).await;
    let open = json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"session","session_id":scope.session_id,"branch_id":scope.branch_id}});
    request(&watch, open.clone()).await;
    frame(&mut out).await;
    request(
        &reader,
        reasoning_send(scope.branch_id, &json!(ItemId::new()), &mixed_input()),
    )
    .await;
    assert_eq!(frame(&mut reads).await["result"], Value::Null);
    gates[1].add_permits(1);
    tokio::time::timeout(Duration::from_secs(3), completes[1].acquire())
        .await
        .expect("call 2 must complete without call 1")
        .unwrap()
        .forget();
    assert_eq!(completes[0].available_permits(), 0);
    request(&reader, open.clone()).await;
    let pending = frame(&mut reads).await["result"].clone();
    let tools = pending["live_items"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["call_id"], "sum-1");
    assert_eq!(tools[1]["call_id"], "sum-2");
    assert_eq!(pending["state"]["history_head"], "1");
    assert!(!pending.to_string().contains("DETAIL_ONLY"));
    request(&reader, json!({"jsonrpc":"2.0","id":5,"method":"watch/close","params":{"watch_id":pending["watch_id"]}})).await;
    assert_eq!(frame(&mut reads).await["result"], Value::Null);
    gates[0].add_permits(1);
    let ended = loop {
        let batch = frame(&mut out).await;
        let events = batch["params"]["events"].as_array().unwrap();
        assert!(!batch.to_string().contains("DETAIL_ONLY"));
        let ended: Vec<_> = events
            .iter()
            .filter(|e| e["type"] == "tool.ended")
            .map(|e| e["item"].clone())
            .collect();
        if !ended.is_empty() {
            break ended;
        }
    };
    assert_eq!(ended.len(), 2, "both facts share one commit and batch");
    for (confirmed, live) in ended.iter().zip(tools) {
        assert_eq!(confirmed["id"], live["id"]);
        assert_eq!(confirmed["position"], live["position"]);
        assert_eq!(confirmed["phase"], "finished");
    }
    assert_eq!(
        next_item_event(&mut out, "message.ended").await["item"]["content"][0]["text"],
        "The sums are 18 and 19."
    );
    app.drain(scope.session_id).await.unwrap();
    request(&reader, json!({"jsonrpc":"2.0","id":3,"method":"session/history","params":{"session_id":scope.session_id,"branch_id":scope.branch_id,"through":ended[1]["position"]}})).await;
    let fixed = frame(&mut reads).await["result"].clone();
    assert_eq!(&fixed["items"].as_array().unwrap()[1..], ended.as_slice());
    assert!(!fixed.to_string().contains("DETAIL_ONLY"));
    request(
        &reader,
        reasoning_send(
            scope.branch_id,
            &json!(ItemId::new()),
            &ash_core::Input::user("recall the sums"),
        ),
    )
    .await;
    assert_eq!(frame(&mut reads).await["result"], Value::Null);
    assert_eq!(
        next_item_event(&mut out, "message.ended").await["item"]["content"][0]["text"],
        "Recalled both."
    );
    assert_eq!(completes[0].available_permits(), 1);
    assert_eq!(completes[1].available_permits(), 0);
    assert!(gates.iter().all(|gate| gate.available_permits() == 0));
    watch.closed.cancel();
    reader.closed.cancel();
    app.shutdown().await.unwrap();
}

struct BrowserBatchModel(Arc<Semaphore>);

impl ModelClient for BrowserBatchModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, current) = request.context.current().unwrap();
        let hold_answer = input == &mixed_input() && !current.is_empty();
        let stream = BatchModel.stream(request)?;
        if !hold_answer {
            return Ok(stream);
        }
        let gate = self.0.clone();
        Ok(Box::pin(
            stream::once(async move {
                gate.acquire_owned().await.unwrap().forget();
                stream
            })
            .flatten(),
        ))
    }
}

#[tokio::test]
#[ignore = "requires cached Node, Vite/Solid dependencies, and Playwright Chromium"]
async fn chromium_parallel_tools_settle_and_reconnect_with_real_backend() -> anyhow::Result<()> {
    use super::browser_tests::{run_browser, BrowserGates};

    let answer = Arc::new(Semaphore::new(0));
    let calls = [Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0))];
    let completed = [Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0))];
    let (app, _) = App::parallel_arithmetic_fixture(
        Arc::new(BrowserBatchModel(answer.clone())),
        calls.clone(),
        Some(completed.clone()),
    )
    .await?;
    run_browser(
        app,
        BrowserGates::Tools {
            answer: &answer,
            calls: &calls,
            completed: &completed,
        },
    )
    .await?;
    assert!(calls
        .iter()
        .chain(&completed)
        .all(|gate| gate.available_permits() == 0));
    Ok(())
}

fn call_event(slot: u64, arguments: Value) -> ModelEvent {
    ModelEvent::ToolCall {
        id: ToolCallId::from_provider(format!("sum-{slot}")),
        name: "add".into(),
        arguments: arguments.to_string(),
    }
}

fn verify_sequential_batches(items: &[Arc<ModelItem>]) {
    for (item, slot) in items[..4].iter().zip(1..=4) {
        let call = item.tool_call().unwrap();
        assert_eq!(call.id, ToolCallId::from_provider(format!("sum-{slot}")));
        assert_eq!(call.arguments, args(slot));
        assert_eq!(call.result.as_ref().unwrap().text, result(slot));
    }
    assert_eq!(items[4].as_ref(), &ModelItem::ResponseEnd);
    assert_eq!(
        items[5].as_ref(),
        &ModelItem::Input(Arc::new(ash_core::Input::user("between batches")))
    );
    let success = items[6].tool_call().unwrap();
    assert_eq!(success.id.as_str(), "sum-1");
    assert_eq!(success.result.as_ref().unwrap().text, result(5));
    let failed = items[7].tool_call().unwrap();
    assert_eq!(failed.id.as_str(), "sum-6");
    assert!(failed
        .result
        .as_ref()
        .unwrap_err()
        .contains("expected two integers"));
    assert_eq!(items[8].as_ref(), &ModelItem::ResponseEnd);
}

struct SequentialModel {
    duplicate: bool,
}

impl ModelClient for SequentialModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, current) = request.context.current().unwrap();
        let events = if input == &mixed_input() {
            assert!(request.context.history().is_empty());
            match current.len() {
                0 => (1..=4).map(|slot| call_event(slot, args(slot))).collect(),
                6 if self.duplicate => vec![call_event(5, args(5)), call_event(5, args(1))],
                6 => vec![
                    call_event(1, args(5)),
                    call_event(6, json!({"a":"wrong","b":17})),
                ],
                9 => {
                    verify_sequential_batches(current);
                    vec![ModelEvent::Text("Both batches settled".into())]
                }
                _ => panic!("unexpected current context: {current:?}"),
            }
        } else {
            assert_eq!(input, &ash_core::Input::user("read the saved batches"));
            assert!(current.is_empty());
            let [(prior_input, prior)] = request.context.history() else {
                panic!("one accepted exchange expected")
            };
            assert_eq!(prior_input.as_ref(), &mixed_input());
            assert_eq!(prior.len(), 11);
            verify_sequential_batches(prior);
            assert_eq!(
                prior[9].as_ref(),
                &ModelItem::Text("Both batches settled".into())
            );
            assert_eq!(prior[10].as_ref(), &ModelItem::ResponseEnd);
            vec![ModelEvent::Text("Replayed once".into())]
        };
        Ok(Box::pin(stream::iter(
            events
                .into_iter()
                .chain([ModelEvent::Stop(StopReason::EndTurn)])
                .map(Ok),
        )))
    }
}

async fn wait_tool_ends(out: &mut mpsc::Receiver<Outbound>) -> (Vec<Value>, bool) {
    loop {
        let frame = frame(out).await;
        let events = frame["params"]["events"]
            .as_array()
            .unwrap_or_else(|| panic!("unexpected notification {frame}"));
        let ended: Vec<_> = events
            .iter()
            .filter(|event| event["type"] == "tool.ended")
            .map(|event| event["item"].clone())
            .collect();
        if !ended.is_empty() {
            return (
                ended,
                events.iter().any(|event| event["type"] == "error.added"),
            );
        }
    }
}

async fn run_sequential_batch_journey(duplicate: bool) {
    let gate = Arc::new(Semaphore::new(0));
    let (app, project) =
        App::arithmetic_fixture(Arc::new(SequentialModel { duplicate }), gate.clone())
            .await
            .unwrap();
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let app = Arc::new(app);
    let (watch, mut out) = connection(app.clone());
    let (reader, mut reads) = connection(app.clone());
    initialize(&watch, &mut out).await;
    initialize(&reader, &mut reads).await;
    request(&watch, json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"session","session_id":scope.session_id,"branch_id":scope.branch_id}})).await;
    frame(&mut out).await;
    request(
        &reader,
        reasoning_send(scope.branch_id, &json!(ItemId::new()), &mixed_input()),
    )
    .await;
    assert_eq!(frame(&mut reads).await["result"], Value::Null);
    next_item_event(&mut out, "tool.progress").await;
    let supplement = ash_core::Input::user("between batches");
    request(&reader, json!({"jsonrpc":"2.0","id":5,"method":"session/send","params":{"branch_id":scope.branch_id,"input_item_id":ItemId::new(),"input":crate::dto::Input::from(&supplement),"mode":"inject"}})).await;
    assert_eq!(frame(&mut reads).await["result"], Value::Null);
    // A spare permit catches either an unexpected retry or a duplicate call.
    gate.add_permits(6);
    let (first, first_failed) = wait_tool_ends(&mut out).await;
    assert!(!first_failed);
    assert_eq!(
        first
            .iter()
            .map(|item| item["call_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["sum-1", "sum-2", "sum-3", "sum-4"]
    );
    assert!(first.iter().all(|item| item["phase"] == "finished"));
    let (second, second_failed) = wait_tool_ends(&mut out).await;
    if duplicate {
        assert!(second_failed);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0]["call_id"], "sum-5");
        assert_eq!(second[0]["phase"], "failed");
        assert_eq!(
            gate.available_permits(),
            2,
            "neither call in the duplicate batch ran"
        );
    } else {
        assert!(!second_failed);
        assert_eq!(
            second
                .iter()
                .map(|item| (&item["call_id"], &item["phase"]))
                .collect::<Vec<_>>(),
            [
                (&json!("sum-1"), &json!("finished")),
                (&json!("sum-6"), &json!("failed"))
            ]
        );
        assert_eq!(
            next_item_event(&mut out, "message.ended").await["item"]["content"][0]["text"],
            "Both batches settled"
        );
        app.drain(scope.session_id).await.unwrap();
        request(
            &reader,
            reasoning_send(
                scope.branch_id,
                &json!(ItemId::new()),
                &ash_core::Input::user("read the saved batches"),
            ),
        )
        .await;
        assert_eq!(frame(&mut reads).await["result"], Value::Null);
        assert_eq!(
            next_item_event(&mut out, "message.ended").await["item"]["content"][0]["text"],
            "Replayed once"
        );
        assert_eq!(
            gate.available_permits(),
            1,
            "replay did not run confirmed calls"
        );
    }
    watch.closed.cancel();
    reader.closed.cancel();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn four_parallel_calls_then_second_batch_and_injected_input_replay_in_order() {
    run_sequential_batch_journey(false).await;
}

#[tokio::test]
async fn duplicate_provider_identity_within_a_batch_prevents_all_its_calls() {
    run_sequential_batch_journey(true).await;
}

const MANY_CALLS: usize = 70;

struct ManyCalls;

fn large_args(slot: usize) -> Value {
    let label = if slot < 2 {
        "x".repeat(50 * 1024)
    } else {
        slot.to_string()
    };
    json!({"a":slot,"b":17,"label":label})
}

fn check_many_calls(items: &[Arc<ModelItem>]) {
    for (slot, item) in items[..MANY_CALLS].iter().enumerate() {
        let call = item.tool_call().unwrap();
        let args = large_args(slot);
        assert_eq!(call.id.as_str(), format!("sum-{slot}"));
        assert_eq!(call.arguments, args);
        assert_eq!(
            call.result.as_ref().unwrap().text,
            format!("{}: {}", slot + 17, args["label"].as_str().unwrap())
        );
    }
    assert_eq!(items[MANY_CALLS].as_ref(), &ModelItem::ResponseEnd);
}

impl ModelClient for ManyCalls {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, current) = request.context.current().unwrap();
        let events = if input == &mixed_input() && current.is_empty() {
            (0..MANY_CALLS)
                .map(|slot| call_event(slot as u64, large_args(slot)))
                .collect()
        } else if input == &mixed_input() {
            check_many_calls(current);
            vec![ModelEvent::Text("done".into())]
        } else {
            let [(_, prior)] = request.context.history() else {
                panic!("missing previous calls")
            };
            check_many_calls(prior);
            vec![ModelEvent::Text("replayed".into())]
        };
        Ok(Box::pin(stream::iter(
            events
                .into_iter()
                .chain([ModelEvent::Stop(StopReason::EndTurn)])
                .map(Ok),
        )))
    }
}

#[tokio::test]
async fn large_tool_batch_runs_once_and_replays_all_arguments_and_results() {
    let gate = Arc::new(Semaphore::new(MANY_CALLS + 1));
    let (app, project) = App::arithmetic_fixture(Arc::new(ManyCalls), gate.clone())
        .await
        .unwrap();
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let app = Arc::new(app);
    let (watch, mut out) = connection(app.clone());
    initialize(&watch, &mut out).await;
    request(&watch, json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"session","session_id":scope.session_id,"branch_id":scope.branch_id}})).await;
    frame(&mut out).await;
    for (input, answer) in [
        (mixed_input(), "done"),
        (ash_core::Input::user("recall"), "replayed"),
    ] {
        app.send(
            scope.branch_id,
            ItemId::new(),
            input,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
        if answer == "done" {
            let (ended, failed) = wait_tool_ends(&mut out).await;
            assert!(!failed);
            assert_eq!(ended.len(), MANY_CALLS);
            assert!(ended.iter().all(|item| item["phase"] == "finished"));
        }
        assert_eq!(
            next_item_event(&mut out, "message.ended").await["item"]["content"][0]["text"],
            answer
        );
        app.drain(scope.session_id).await.unwrap();
    }
    assert_eq!(gate.available_permits(), 1);
    watch.closed.cancel();
    app.shutdown().await.unwrap();
}
