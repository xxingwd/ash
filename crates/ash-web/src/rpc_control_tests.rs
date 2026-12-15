use super::*;

struct Held;
impl ModelClient for Held {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        Ok(Box::pin(
            stream::iter([Ok(ModelEvent::Text("held output".into()))]).chain(stream::pending()),
        ))
    }
}

async fn call(
    conn: &Arc<Connection>,
    replies: &mut mpsc::Receiver<Outbound>,
    method: &str,
    params: Value,
) -> Value {
    request(
        conn,
        json!({"jsonrpc":"2.0","id":7,"method":method,"params":params}),
    )
    .await;
    frame(replies).await
}

fn assert_null(reply: Value) {
    assert_eq!(reply.get("result"), Some(&Value::Null), "{reply}");
}

async fn running(out: &mut mpsc::Receiver<Outbound>) -> Value {
    loop {
        let event = next_item_event(out, "execution.updated").await;
        if !event["execution_id"].is_null() {
            next_item_event(out, "message.started").await;
            return event["execution_id"].clone();
        }
    }
}

#[tokio::test]
async fn controls_preserve_submission_receipts_and_fence_replacement_executions() {
    let (app, project) = App::session_fixture(Arc::new(Held)).await.unwrap();
    let app = Arc::new(app);
    let (conn, mut replies) = connection(app.clone());
    let (watch, mut out) = connection(app.clone());
    initialize(&conn, &mut replies).await;
    initialize(&watch, &mut out).await;
    let session = SessionId::new();
    let first = ItemId::new();
    let start = json!({"session_id":session,"project_id":project,"model":"fixture/text","input_item_id":first,
        "input": crate::dto::Input::from(&ash_core::Input::user("first"))});
    let receipt = call(&conn, &mut replies, "session/start", start.clone()).await;
    let branch = receipt["result"]["branch_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{receipt}"))
        .parse()
        .unwrap();
    assert_eq!(
        receipt["result"],
        json!({"session_id":session,"branch_id":branch,"input_item_id":first})
    );
    request(&watch, json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"session","session_id":session,"branch_id":branch}})).await;
    let opened = frame(&mut out).await;
    let first_execution = if opened["result"]["state"]["execution_id"].is_null() {
        running(&mut out).await
    } else {
        opened["result"]["state"]["execution_id"].clone()
    };
    assert_eq!(
        call(&conn, &mut replies, "session/start", start.clone()).await,
        receipt
    );
    let mut changed = start;
    changed["input"]["content"][0]["text"] = json!("different");
    assert_eq!(
        call(&conn, &mut replies, "session/start", changed).await["error"]["data"]["kind"],
        "Conflict"
    );
    let exact = |execution| json!({"session_id":session,"execution_id":execution});
    let target = |item| json!({"session_id":session,"input_item_id":item});
    let held = |item, execution: &Value| json!({"session_id":session,"input_item_id":item,"execution_id":execution});
    let root = json!({"root_id":session});
    assert_null(
        call(
            &conn,
            &mut replies,
            "session/cancel",
            exact(first_execution.clone()),
        )
        .await,
    );
    tokio::time::timeout(Duration::from_secs(5), app.drain(session))
        .await
        .unwrap()
        .unwrap();
    let next = ItemId::new();
    request(
        &conn,
        reasoning_send(branch, &json!(next), &ash_core::Input::user("replacement")),
    )
    .await;
    assert_null(frame(&mut replies).await);
    let replacement = running(&mut out).await;
    assert_ne!(replacement, first_execution);
    assert_null(
        call(
            &conn,
            &mut replies,
            "session/cancel",
            exact(first_execution.clone()),
        )
        .await,
    );
    for params in [
        held(first, &first_execution),
        held(first, &replacement),
        held(next, &first_execution),
    ] {
        assert_eq!(
            call(&conn, &mut replies, "session/cancelInput", params).await["error"]["data"]["kind"],
            "Conflict"
        );
    }
    let scope = ash_app::session_publication::BranchScope {
        session_id: session,
        branch_id: branch,
    };
    let pending = ItemId::new();
    let input = mixed_input();
    request(&conn, reasoning_send(branch, &json!(pending), &input)).await;
    assert_null(frame(&mut replies).await);
    let expected = json!({"input": crate::dto::Input::from(&input), "mode": "followup"});
    for _ in 0..2 {
        assert_eq!(
            call(&conn, &mut replies, "session/withdraw", target(pending)).await["result"],
            expected
        );
    }
    assert_eq!(
        call(&conn, &mut replies, "session/withdraw", target(first)).await["error"]["data"]["kind"],
        "Conflict"
    );
    assert_eq!(
        call(
            &conn,
            &mut replies,
            "session/withdraw",
            json!({"session_id":SessionId::new(),"input_item_id":pending})
        )
        .await["error"]["data"]["kind"],
        "NotFound"
    );
    let snapshot = app.watch_session(scope).await.unwrap();
    assert_eq!(snapshot.snapshot().baseline.queue.total, 0);
    assert_eq!(&*snapshot.snapshot().baseline.held_input_ids, &[next]);
    assert_eq!(
        json!(snapshot.snapshot().baseline.execution_id.unwrap().0),
        replacement
    );
    drop(snapshot);
    let preserved = ItemId::new();
    request(
        &conn,
        reasoning_send(
            branch,
            &json!(preserved),
            &ash_core::Input::user("resume me"),
        ),
    )
    .await;
    assert_null(frame(&mut replies).await);
    assert_null(call(&conn, &mut replies, "session/stop", root.clone()).await);
    let snapshot = app.watch_session(scope).await.unwrap();
    assert_eq!(snapshot.snapshot().baseline.queue.entries[0].id, preserved);
    assert!(
        snapshot.snapshot().baseline.queue.paused
            && snapshot.snapshot().baseline.execution_id.is_none()
    );
    drop(snapshot);
    assert_null(call(&conn, &mut replies, "session/resume", root).await);
    let resumed = running(&mut out).await;
    assert_ne!(resumed, replacement);
    assert_null(
        call(
            &conn,
            &mut replies,
            "session/cancelInput",
            held(preserved, &resumed),
        )
        .await,
    );
    tokio::time::timeout(Duration::from_secs(5), app.drain(session))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        app.watch_session(scope)
            .await
            .unwrap()
            .snapshot()
            .baseline
            .last_result,
        Some(ash_app::session_publication::ExecutionResult::Cancelled)
    );
    conn.closed.cancel();
    watch.closed.cancel();
    app.shutdown().await.unwrap();
}

struct SteeringModel(Arc<Semaphore>);
impl ModelClient for SteeringModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        use ash_core::ModelItem;
        let (input, current) = request.context.current().unwrap();
        let supplement = |text| Arc::new(ModelItem::Input(Arc::new(ash_core::Input::user(text))));
        let steer = Arc::new(ModelItem::Input(Arc::new(mixed_input())));
        let first_inject = supplement("idle inject");
        let during_tool = supplement("during tool");
        let response = if input == &ash_core::Input::user("first") {
            assert_eq!(current[0], first_inject);
            if current.len() == 1 {
                ModelEvent::ToolCall {
                    id: ash_core::ToolCallId::from_provider("sum".to_owned()),
                    name: "add".into(),
                    arguments: "{\"a\":1,\"b\":2}".into(),
                }
            } else {
                assert!(current[1].tool_call().unwrap().result.is_ok());
                assert_eq!(
                    current[2..],
                    [
                        Arc::new(ModelItem::ResponseEnd),
                        supplement("promote me"),
                        steer,
                        during_tool
                    ]
                );
                ModelEvent::Text("used supplements".into())
            }
        } else if input == &ash_core::Input::user("recall") {
            let [(prior_input, prior)] = request.context.history() else {
                panic!("one prior exchange expected")
            };
            assert_eq!(prior_input.as_ref(), &ash_core::Input::user("first"));
            assert_eq!(prior[0], first_inject);
            assert_eq!(
                prior[3..],
                [
                    supplement("promote me"),
                    steer,
                    during_tool,
                    Arc::new(ModelItem::Text("used supplements".into())),
                    Arc::new(ModelItem::ResponseEnd)
                ]
            );
            let release = self.0.clone();
            return Ok(Box::pin(
                stream::iter([Ok(ModelEvent::Text("replayed supplements".into()))]).chain(
                    stream::once(async move {
                        release.acquire_owned().await.unwrap().forget();
                        Ok(ModelEvent::Stop(StopReason::EndTurn))
                    }),
                ),
            ));
        } else {
            assert_eq!(input, &ash_core::Input::user("late inject"));
            assert_eq!(request.context.history().len(), 2);
            ModelEvent::Text("resumed passive queue".into())
        };
        Ok(Box::pin(stream::iter([
            Ok(response),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn queue_paging_promotion_and_inject_use_the_real_inbox_and_replay() {
    let gate = Arc::new(Semaphore::new(0));
    let final_reply = Arc::new(Semaphore::new(0));
    let (app, project) =
        App::arithmetic_fixture(Arc::new(SteeringModel(final_reply.clone())), gate.clone())
            .await
            .unwrap();
    let app = Arc::new(app);
    let (conn, mut replies) = connection(app.clone());
    let (watch, mut out) = connection(app.clone());
    initialize(&conn, &mut replies).await;
    initialize(&watch, &mut out).await;
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let (session, branch) = (scope.session_id, scope.branch_id);
    let open = json!({"kind":"session","session_id":session,"branch_id":branch});
    assert!(call(&watch, &mut out, "watch/open", open.clone())
        .await
        .get("result")
        .is_some());
    let send = |id, input: ash_core::Input, mode| json!({"branch_id":branch,"input_item_id":id,"input":crate::dto::Input::from(&input),"mode":mode});
    let drain = || async {
        tokio::time::timeout(Duration::from_secs(5), app.drain(session))
            .await
            .unwrap()
            .unwrap()
    };
    let idle_inject = ItemId::new();
    assert_null(
        call(
            &conn,
            &mut replies,
            "session/send",
            send(idle_inject, ash_core::Input::user("idle inject"), "inject"),
        )
        .await,
    );
    drain().await;
    let idle = app.watch_session(scope).await.unwrap();
    assert!(idle.snapshot().baseline.history_head.is_none());
    assert_eq!(idle.snapshot().baseline.queue.total, 1);
    assert!(idle.snapshot().baseline.held_input_ids.is_empty());
    drop(idle);
    let first = ItemId::new();
    assert_null(
        call(
            &conn,
            &mut replies,
            "session/send",
            send(first, ash_core::Input::user("first"), "followup"),
        )
        .await,
    );
    let started = next_item_event(&mut out, "execution.updated").await;
    assert_eq!(started["held_input_ids"], json!([first]));
    let execution = started["execution_id"].clone();
    let supplemented = next_item_event(&mut out, "execution.updated").await;
    assert_eq!(supplemented["execution_id"], execution);
    assert_eq!(supplemented["held_input_ids"], json!([first, idle_inject]));
    next_item_event(&mut out, "tool.started").await;
    let fillers: [_; 6] = std::array::from_fn(|_| ItemId::new());
    for id in fillers {
        assert_null(
            call(
                &conn,
                &mut replies,
                "session/send",
                send(id, ash_core::Input::user("filler"), "followup"),
            )
            .await,
        );
    }
    let promoted = ItemId::new();
    let original = send(promoted, ash_core::Input::user("promote me"), "followup");
    assert_null(call(&conn, &mut replies, "session/send", original.clone()).await);
    let steered = ItemId::new();
    assert_null(
        call(
            &conn,
            &mut replies,
            "session/send",
            send(steered, mixed_input(), "steer"),
        )
        .await,
    );
    let injected = send(
        ItemId::new(),
        ash_core::Input::user("during tool"),
        "inject",
    );
    assert_null(call(&conn, &mut replies, "session/send", injected.clone()).await);
    let snapshot = call(&conn, &mut replies, "watch/open", open.clone()).await["result"].clone();
    let queue = &snapshot["state"]["queue"];
    assert_eq!(
        snapshot["state"]["held_input_ids"],
        json!([first, idle_inject])
    );
    assert_eq!(queue["total"], 9);
    assert_eq!(queue["entries"][0]["id"], json!(fillers[0]));
    let before = json!({"session_id":session,"branch_id":branch,"version":queue["version"],"after":queue["next"]});
    let tail = call(&conn, &mut replies, "session/queue", before.clone()).await["result"].clone();
    assert_eq!(tail["entries"][0]["id"], json!(promoted));
    assert_eq!(tail["entries"][1]["id"], json!(steered));
    assert_eq!(tail["entries"][2]["id"], injected["input_item_id"]);
    assert_eq!(tail["entries"][2]["mode"], "inject");
    assert_eq!(tail["next"], Value::Null);
    assert_null(
        call(
            &conn,
            &mut replies,
            "watch/close",
            json!({"watch_id":snapshot["watch_id"]}),
        )
        .await,
    );
    assert_null(
        call(
            &conn,
            &mut replies,
            "session/promote",
            json!({"branch_id":branch,"input_item_id":promoted,"execution_id":execution}),
        )
        .await,
    );
    assert_eq!(
        call(&conn, &mut replies, "session/queue", before).await["error"]["data"]["kind"],
        "Conflict"
    );
    assert_null(call(&conn, &mut replies, "session/send", original).await);
    for id in fillers {
        let result = call(
            &conn,
            &mut replies,
            "session/withdraw",
            json!({"session_id":session,"input_item_id":id}),
        )
        .await;
        assert_eq!(result["result"]["mode"], "followup");
    }
    gate.add_permits(1);
    let supplemented = next_item_event(&mut out, "execution.updated").await;
    assert_eq!(supplemented["execution_id"], execution);
    assert_eq!(
        supplemented["held_input_ids"],
        json!([
            json!(first),
            json!(idle_inject),
            json!(promoted),
            json!(steered),
            injected["input_item_id"].clone()
        ])
    );
    assert_eq!(
        next_item_event(&mut out, "message.ended").await["item"]["content"][0]["text"],
        "used supplements"
    );
    drain().await;
    assert_null(call(&conn, &mut replies, "session/send", injected).await);
    assert_null(
        call(
            &conn,
            &mut replies,
            "session/send",
            send(ItemId::new(), ash_core::Input::user("recall"), "followup"),
        )
        .await,
    );
    next_item_event(&mut out, "message.started").await;
    let late = ItemId::new();
    assert_null(
        call(
            &conn,
            &mut replies,
            "session/send",
            send(late, ash_core::Input::user("late inject"), "inject"),
        )
        .await,
    );
    final_reply.add_permits(1);
    assert_eq!(
        next_item_event(&mut out, "message.ended").await["item"]["content"][0]["text"],
        "replayed supplements"
    );
    drain().await;
    let idle = app.watch_session(scope).await.unwrap();
    assert!(idle.snapshot().baseline.execution_id.is_none());
    assert!(idle.snapshot().baseline.held_input_ids.is_empty());
    assert_eq!(idle.snapshot().baseline.queue.entries[0].id, late);
    drop(idle);
    assert_null(
        call(
            &conn,
            &mut replies,
            "session/resume",
            json!({"root_id":session}),
        )
        .await,
    );
    assert_eq!(
        next_item_event(&mut out, "message.added").await["item"]["id"],
        json!(late)
    );
    assert_eq!(
        next_item_event(&mut out, "message.ended").await["item"]["content"][0]["text"],
        "resumed passive queue"
    );
    drain().await;
    conn.closed.cancel();
    watch.closed.cancel();
    app.shutdown().await.unwrap();
}
