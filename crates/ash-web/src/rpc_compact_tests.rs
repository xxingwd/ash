use super::*;

const OLD: &str = "OLD_PREFIX_ANCHOR";
const SUMMARY_TEXT: &str = "Compacted handoff: retain constraint Z. DETAIL_ONLY";
struct CompactModel {
    complete: Arc<Semaphore>,
    entered: Arc<Semaphore>,
}
impl ModelClient for CompactModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let input = request.context.current().unwrap().0.text();
        let answer = match input.as_str() {
            "seed" => format!("{OLD} {}", "old raw context ".repeat(1800)),
            "continue" => {
                assert_eq!(request.context.summary(), Some(SUMMARY_TEXT));
                assert!(request.context.history().is_empty());
                "constraint Z remains".into()
            }
            "continue raw" => {
                assert!(request.context.summary().is_none());
                let [(original, reply)] = request.context.history() else {
                    panic!("expected the old exchange")
                };
                assert_eq!(original.text(), "seed");
                assert!(
                    matches!(reply[0].as_ref(), ash_core::ModelItem::Text(text) if text.starts_with(OLD))
                );
                "raw prefix remains".into()
            }
            prompt => {
                assert!(
                    prompt.contains(OLD),
                    "compaction must consume the real prefix"
                );
                assert!(request.tools.is_empty());
                self.entered.add_permits(1);
                let complete = self.complete.clone();
                return Ok(Box::pin(
                    stream::iter([Ok(ModelEvent::Text(SUMMARY_TEXT.into()))]).chain(stream::once(
                        async move {
                            complete.acquire_owned().await.unwrap().forget();
                            Ok(ModelEvent::Stop(StopReason::EndTurn))
                        },
                    )),
                ));
            }
        };
        Ok(Box::pin(stream::iter([
            Ok(ModelEvent::Text(answer)),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn manual_compact_preserves_fixed_history_and_the_next_request_uses_the_summary() {
    let gate = Arc::new(Semaphore::new(0));
    let (app, project) = App::session_fixture(Arc::new(CompactModel {
        complete: gate.clone(),
        entered: Arc::new(Semaphore::new(0)),
    }))
    .await
    .unwrap();
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let app = Arc::new(app);
    let (watch, mut out) = connection(app.clone());
    let (client, mut replies) = connection(app.clone());
    initialize(&watch, &mut out).await;
    initialize(&client, &mut replies).await;
    let open = json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"session","session_id":scope.session_id,"branch_id":scope.branch_id}});
    request(&watch, open.clone()).await;
    frame(&mut out).await;
    let compact = move |revision| json!({"jsonrpc":"2.0","id":7,"method":"session/compact","params":{"session_id":scope.session_id,"expected_revision":revision}});
    request(&client, compact("0")).await;
    assert_eq!(
        frame(&mut replies).await["error"]["data"]["kind"],
        "Forbidden"
    );
    request(
        &client,
        reasoning_send(
            scope.branch_id,
            &json!(ItemId::new()),
            &ash_core::Input::user("seed"),
        ),
    )
    .await;
    assert_eq!(frame(&mut replies).await["result"], Value::Null);
    let original = next_item_event(&mut out, "message.ended").await;
    app.drain(scope.session_id).await.unwrap();
    request(&client, compact("1")).await;
    assert_eq!(
        frame(&mut replies).await["error"]["data"]["kind"],
        "Conflict"
    );
    let submitting = tokio::spawn({
        let client = client.clone();
        async move { request(&client, compact("0")).await }
    });
    let live = tokio::select! {
        live = next_item_event(&mut out, "summary.started") => live,
        reply = frame(&mut replies) => panic!("compaction replied before starting: {reply}"),
    };
    let item = &live["item"];
    assert_eq!(item["phase"], "running");
    assert_ne!(item["position"], original["item"]["position"]);
    assert!(!live.to_string().contains("DETAIL_ONLY"));
    let (reader, mut reads) = connection(app.clone());
    initialize(&reader, &mut reads).await;
    request(&reader, open).await;
    let running = frame(&mut reads).await["result"].clone();
    assert_eq!(running["live_items"], json!([item]));
    assert_eq!(
        running["state"]["history_head"],
        original["item"]["position"]
    );
    request(&reader, json!({"jsonrpc":"2.0","id":5,"method":"watch/close","params":{"watch_id":running["watch_id"]}})).await;
    assert_eq!(frame(&mut reads).await["result"], Value::Null);
    let detail = json!({"jsonrpc":"2.0","id":8,"method":"session/itemDetail","params":{"session_id":scope.session_id,"branch_id":scope.branch_id,"item_id":item["id"]}});
    request(&reader, detail.clone()).await;
    assert_eq!(
        frame(&mut reads).await["result"],
        json!({"kind":"summary","item_id":item["id"],"result":null})
    );
    gate.add_permits(1);
    submitting.await.unwrap();
    assert_eq!(frame(&mut replies).await["result"], Value::Null);
    let ended = next_item_event(&mut out, "summary.ended").await;
    assert_eq!(ended["item"]["phase"], "finished");
    assert_eq!(ended["item"]["id"], item["id"]);
    assert_eq!(ended["item"]["position"], item["position"]);
    assert!(!ended.to_string().contains("DETAIL_ONLY"));
    let mut wrong_branch = detail.clone();
    wrong_branch["params"]["branch_id"] = json!(ash_core::BranchId::new());
    request(&reader, wrong_branch).await;
    assert!(frame(&mut reads).await.get("error").is_some());
    request(&reader, detail).await;
    let result = frame(&mut reads).await["result"].clone();
    assert_eq!(
        result["result"],
        json!({"text":SUMMARY_TEXT,"covered":{"session_id":scope.session_id,"branch_id":scope.branch_id,"through":original["item"]["position"]}})
    );
    for through in [&original["item"]["position"], &item["position"]] {
        request(&reader, json!({"jsonrpc":"2.0","id":9,"method":"session/history","params":{"session_id":scope.session_id,"branch_id":scope.branch_id,"through":through}})).await;
        let items = frame(&mut reads).await["result"]["items"].clone();
        assert_eq!(items[1], original["item"]);
        if *through == item["position"] {
            assert_eq!(items[2], ended["item"]);
        } else {
            assert_eq!(items.as_array().unwrap().len(), 2);
        }
        assert!(!items.to_string().contains("DETAIL_ONLY"));
    }
    app.drain(scope.session_id).await.unwrap();
    request(
        &client,
        reasoning_send(
            scope.branch_id,
            &json!(ItemId::new()),
            &ash_core::Input::user("continue"),
        ),
    )
    .await;
    assert_eq!(frame(&mut replies).await["result"], Value::Null);
    assert_eq!(
        next_item_event(&mut out, "message.ended").await["item"]["content"][0]["text"],
        "constraint Z remains"
    );
    watch.closed.cancel();
    client.closed.cancel();
    reader.closed.cancel();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn stop_cancels_compaction_without_replacing_the_model_prefix() {
    let entered = Arc::new(Semaphore::new(0));
    let (app, project) = App::session_fixture(Arc::new(CompactModel {
        complete: Arc::new(Semaphore::new(0)),
        entered: entered.clone(),
    }))
    .await
    .unwrap();
    let scope = app
        .create_session(SessionId::new(), project, None)
        .await
        .unwrap();
    let app = Arc::new(app);
    let (watch, mut out) = connection(app.clone());
    let (client, mut replies) = connection(app.clone());
    let (reader, mut reads) = connection(app.clone());
    initialize(&watch, &mut out).await;
    initialize(&client, &mut replies).await;
    initialize(&reader, &mut reads).await;
    request(&watch, json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"session","session_id":scope.session_id,"branch_id":scope.branch_id}})).await;
    frame(&mut out).await;
    request(
        &client,
        reasoning_send(
            scope.branch_id,
            &json!(ItemId::new()),
            &ash_core::Input::user("seed"),
        ),
    )
    .await;
    assert_eq!(frame(&mut replies).await["result"], Value::Null);
    next_item_event(&mut out, "message.ended").await;
    app.drain(scope.session_id).await.unwrap();
    let compact = json!({"jsonrpc":"2.0","id":7,"method":"session/compact","params":{"session_id":scope.session_id,"expected_revision":"0"}});
    let submitting = tokio::spawn({
        let client = client.clone();
        let compact = compact.clone();
        async move { request(&client, compact).await }
    });
    let live = next_item_event(&mut out, "summary.started").await;
    tokio::time::timeout(Duration::from_secs(5), entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    request(&reader, compact).await;
    assert_eq!(frame(&mut reads).await["error"]["data"]["kind"], "Busy");
    tokio::time::timeout(Duration::from_secs(5), app.stop(scope.session_id))
        .await
        .unwrap()
        .unwrap();
    submitting.await.unwrap();
    assert!(frame(&mut replies).await.get("error").is_some());
    let ended = next_item_event(&mut out, "summary.ended").await;
    assert_eq!(ended["item"]["phase"], "cancelled");
    assert_eq!(ended["item"]["id"], live["item"]["id"]);
    request(&reader, json!({"jsonrpc":"2.0","id":8,"method":"session/itemDetail","params":{"session_id":scope.session_id,"branch_id":scope.branch_id,"item_id":ended["item"]["id"]}})).await;
    assert_eq!(frame(&mut reads).await["result"]["result"], Value::Null);
    request(
        &client,
        reasoning_send(
            scope.branch_id,
            &json!(ItemId::new()),
            &ash_core::Input::user("continue raw"),
        ),
    )
    .await;
    assert_eq!(frame(&mut replies).await["result"], Value::Null);
    assert_eq!(
        next_item_event(&mut out, "message.ended").await["item"]["content"][0]["text"],
        "raw prefix remains"
    );
    watch.closed.cancel();
    client.closed.cancel();
    reader.closed.cancel();
    app.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "requires cached Node, Vite/Solid dependencies, and Playwright Chromium"]
async fn chromium_manual_summary_preserves_history_with_real_backend() -> anyhow::Result<()> {
    use super::browser_tests::{run_browser, BrowserGates};

    let gate = Arc::new(Semaphore::new(0));
    let (app, _) = App::session_fixture(Arc::new(CompactModel {
        complete: gate.clone(),
        entered: Arc::new(Semaphore::new(0)),
    }))
    .await?;
    run_browser(app, BrowserGates::Compact(&gate)).await
}
