use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn goal_rpcs_share_revision_checks_and_never_authorize_execution() {
    struct Counting(AtomicUsize);
    impl ModelClient for Counting {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            TestModel.stream(request)
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Counting(AtomicUsize::new(0)));
    let app = embedded_model(directory.path(), model.clone()).await;
    let owner = ash_core::SessionId::new();
    app.create_session(owner, app.projects().await.unwrap()[0].id, None, None)
        .await
        .unwrap();
    let session = app.session(owner).await.unwrap().session;
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version":22}),
    )
    .await;
    assert!(response(&mut socket, "init").await.get("error").is_none());
    send_rpc(
        &mut socket,
        "read",
        "goal/read",
        object!({"session_id":owner}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "read").await["result"],
        object!({"session_id":owner,"revision":"0","goal":null,"updated_by":null})
    );
    send_rpc(&mut socket, "create", "goal/update", object!({"session_id":owner,"expected_revision":"0","action":{"kind":"create","content":"Review the fixture"}})).await;
    let created = response(&mut socket, "create").await;
    assert_eq!(created["result"]["revision"], "1");
    assert_eq!(
        created["result"]["goal"]["state"],
        object!({"kind":"paused"})
    );
    assert_eq!(created["result"]["updated_by"], Value::Null);
    send_rpc(
        &mut socket,
        "stale",
        "goal/update",
        object!({"session_id":owner,"expected_revision":"0","action":{"kind":"clear"}}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "stale").await["error"]["data"]["kind"],
        "Conflict"
    );
    for (id, params) in [
        (
            "numeric",
            object!({"session_id":owner,"expected_revision":1,"action":{"kind":"activate"}}),
        ),
        (
            "unknown",
            object!({"session_id":owner,"expected_revision":"1","action":{"kind":"activate","verified":true}}),
        ),
        (
            "caller",
            object!({"session_id":owner,"expected_revision":"1","action":{"kind":"pause"},"updated_by":{}}),
        ),
    ] {
        send_rpc(&mut socket, id, "goal/update", params).await;
        assert_eq!(
            response(&mut socket, id).await["error"]["code"],
            -32602,
            "{id}"
        );
    }
    send_rpc(
        &mut socket,
        "active",
        "goal/update",
        object!({"session_id":owner,"expected_revision":"1","action":{"kind":"activate"}}),
    )
    .await;
    let active = response(&mut socket, "active").await;
    assert_eq!(
        active["result"]["goal"]["state"],
        object!({"kind":"active"})
    );
    assert_eq!(active["result"]["revision"], "2");
    app.drain(owner).await.unwrap();
    assert_eq!(model.0.load(Ordering::SeqCst), 0);
    assert_eq!(app.session(owner).await.unwrap().session, session);
    assert!(!app.session(owner).await.unwrap().dispatch_enabled);

    app.followup(
        session.selected_branch_id,
        ash_core::ItemId::new(),
        "explicit fixture task".into(),
        None,
    )
    .await
    .unwrap();
    app.drain(owner).await.unwrap();
    let history = app.export_history(owner).await.unwrap();
    let item = history
        .iter()
        .flat_map(|(_, items)| items)
        .find(|item| {
            matches!(&item.body,
        ash_core::ItemBody::Message { source: ash_core::MessageSource::Assistant, content, .. }
        if content.iter().any(|part| matches!(part, ash_core::MessageContent::Text { .. })))
        })
        .unwrap();
    let evidence = object!({"kind":"item","target":{"session_id":owner,"item_id":item.id,"content_index":null}});
    send_rpc(&mut socket, "complete", "goal/update", object!({"session_id":owner,"expected_revision":"2","action":{"kind":"complete","claim":"Fixture answer recorded, not independently verified","evidence":[evidence]}})).await;
    let completed = response(&mut socket, "complete").await;
    assert_eq!(completed["result"]["goal"]["state"]["kind"], "completed");
    assert_eq!(
        completed["result"]["goal"]["state"]["evidence"],
        object!([evidence])
    );
    assert!(completed["result"]["goal"]["state"]
        .get("verified")
        .is_none());
    assert_eq!(completed["result"]["revision"], "3");
    send_rpc(
        &mut socket,
        "clear",
        "goal/update",
        object!({"session_id":owner,"expected_revision":"3","action":{"kind":"clear"}}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "clear").await["result"],
        object!({"session_id":owner,"revision":"4","goal":null,"updated_by":null})
    );
    assert_eq!(app.export_history(owner).await.unwrap(), history);
    assert_eq!(model.0.load(Ordering::SeqCst), 1);
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}

#[test]
fn goal_wire_revisions_remain_exact_above_the_javascript_integer_range() {
    let record = ash_app::GoalRecord {
        session_id: "00000000-0000-4000-8000-000000000001".parse().unwrap(),
        revision: 9_007_199_254_740_993,
        goal: Some(ash_app::Goal {
            content: "Goal content".into(),
            progress: "Evidence recorded".into(),
            state: ash_app::GoalState::Completed {
                claim: "Unverified claim".into(),
                evidence: vec![],
            },
        }),
        updated_by: None,
    };
    insta::assert_json_snapshot!(dto::GoalRecord::from(&record), @r#"
    {
      "session_id": "00000000-0000-4000-8000-000000000001",
      "revision": "9007199254740993",
      "goal": {
        "content": "Goal content",
        "progress": "Evidence recorded",
        "state": {
          "kind": "completed",
          "claim": "Unverified claim",
          "evidence": []
        }
      },
      "updated_by": null
    }
    "#);
}

#[tokio::test]
async fn goal_continuation_rpc_requires_explicit_bounded_authorization_and_allows_disarming_inflight(
) {
    struct Held {
        calls: AtomicUsize,
        entered: tokio::sync::Notify,
        release: Arc<tokio::sync::Notify>,
    }
    impl ModelClient for Held {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.entered.notify_one();
            let release = self.release.clone();
            Ok(Box::pin(futures::stream::once(async move {
                release.notified().await;
                Ok(ash_core::ModelEvent::Stop(ash_core::StopReason::EndTurn))
            })))
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Held {
        calls: AtomicUsize::new(0),
        entered: tokio::sync::Notify::new(),
        release: Arc::new(tokio::sync::Notify::new()),
    });
    let app = embedded_model(directory.path(), model.clone()).await;
    let owner = ash_core::SessionId::new();
    app.create_session(owner, app.projects().await.unwrap()[0].id, None, None)
        .await
        .unwrap();
    app.update_goal(
        owner,
        0,
        ash_app::GoalAction::Create {
            content: "explicitly authorized work".into(),
        },
    )
    .await
    .unwrap();
    app.update_goal(owner, 1, ash_app::GoalAction::Activate {})
        .await
        .unwrap();
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version":22}),
    )
    .await;
    assert!(response(&mut socket, "init").await.get("error").is_none());
    for method in ["goal/continuation", "goal/disarm"] {
        send_rpc(&mut socket, method, method, object!({"session_id":owner})).await;
        assert_eq!(response(&mut socket, method).await["result"], Value::Null);
    }
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    for (index, policy) in [
        object!({"max_rounds":0,"max_stalled_rounds":1,"max_seconds":60}),
        object!({"max_rounds":17,"max_stalled_rounds":1,"max_seconds":60}),
        object!({"max_rounds":2,"max_stalled_rounds":3,"max_seconds":60}),
        object!({"max_rounds":2,"max_stalled_rounds":0,"max_seconds":60}),
        object!({"max_rounds":2,"max_stalled_rounds":1,"max_seconds":0}),
        object!({"max_rounds":2,"max_stalled_rounds":1,"max_seconds":3601}),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("policy-{index}");
        send_rpc(
            &mut socket,
            &id,
            "goal/arm",
            object!({"session_id":owner,"expected_revision":"2","policy":policy}),
        )
        .await;
        assert_eq!(
            response(&mut socket, &id).await["error"]["data"]["kind"],
            "InvalidParams"
        );
    }
    let policy = object!({"max_rounds":2,"max_stalled_rounds":1,"max_seconds":60});
    for (id, params) in [
        (
            "numeric",
            object!({"session_id":owner,"expected_revision":2,"policy":policy}),
        ),
        (
            "caller",
            object!({"session_id":owner,"expected_revision":"2","policy":policy,"caller":owner}),
        ),
        (
            "extra-policy",
            object!({"session_id":owner,"expected_revision":"2","policy":{"max_rounds":2,"max_stalled_rounds":1,"max_seconds":60,"forever":true}}),
        ),
    ] {
        send_rpc(&mut socket, id, "goal/arm", params).await;
        assert_eq!(response(&mut socket, id).await["error"]["code"], -32602);
    }
    send_rpc(
        &mut socket,
        "stale",
        "goal/arm",
        object!({"session_id":owner,"expected_revision":"1","policy":policy}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "stale").await["error"]["data"]["kind"],
        "Conflict"
    );
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    send_rpc(
        &mut socket,
        "arm",
        "goal/arm",
        object!({"session_id":owner,"expected_revision":"2","policy":policy}),
    )
    .await;
    let armed = response(&mut socket, "arm").await;
    assert_eq!(armed["result"]["goal_revision"], "2");
    assert_eq!(armed["result"]["policy"], policy);
    assert_eq!(armed["result"]["status"], object!({"kind":"armed"}));
    tokio::time::timeout(std::time::Duration::from_secs(5), model.entered.notified())
        .await
        .unwrap();
    send_rpc(
        &mut socket,
        "read",
        "goal/continuation",
        object!({"session_id":owner}),
    )
    .await;
    let running = response(&mut socket, "read").await;
    assert_eq!(running["result"]["rounds_started"], 1);
    assert!(running["result"]["in_flight"].is_string());
    send_rpc(
        &mut socket,
        "disarm",
        "goal/disarm",
        object!({"session_id":owner}),
    )
    .await;
    let disarmed = response(&mut socket, "disarm").await;
    assert_eq!(
        disarmed["result"]["status"],
        object!({"kind":"disarmed","reason":"explicit"})
    );
    assert_eq!(
        disarmed["result"]["in_flight"],
        running["result"]["in_flight"]
    );
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    model.release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.drain(owner))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    let history = app.export_history(owner).await.unwrap();
    assert!(history
        .iter()
        .flat_map(|(_, items)| items)
        .any(|item| matches!(
            &item.body,
            ash_core::ItemBody::Message {
                source: ash_core::MessageSource::Goal { revision: 2 },
                ..
            }
        )));

    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}

#[test]
fn goal_continuation_dto_preserves_large_revision_and_typed_origin() {
    let record = ash_app::GoalContinuation {
        session_id: ash_core::SessionId::new(),
        goal_revision: u64::MAX,
        policy: ash_app::GoalPolicy {
            max_rounds: 16,
            max_stalled_rounds: 16,
            max_seconds: 3600,
        },
        rounds_started: 16,
        stalled_rounds: 15,
        in_flight: Some(ash_core::TurnId::new()),
        status: ash_app::GoalContinuationStatus::Disarmed {
            reason: ash_app::GoalDisarmReason::RoundLimit,
        },
    };
    let value = serde_json::to_value(dto::GoalContinuation::from(&record)).unwrap();
    assert_eq!(value["goal_revision"], "18446744073709551615");
    assert_eq!(value["rounds_started"], 16);
    assert_eq!(
        value["status"],
        object!({"kind":"disarmed","reason":"round_limit"})
    );
    assert_eq!(
        serde_json::to_value(dto::MessageSource::from(&ash_core::MessageSource::Goal {
            revision: u64::MAX
        }))
        .unwrap(),
        object!({"kind":"goal","revision":"18446744073709551615"})
    );
}

#[tokio::test]
async fn goal_arm_rpc_rejects_child_and_bot_roles_and_human_send_cannot_claim_goal_origin() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path()).await;
    let owner = ash_core::SessionId::new();
    app.create_session(owner, app.projects().await.unwrap()[0].id, None, None)
        .await
        .unwrap();
    let branch = app.session(owner).await.unwrap().session.selected_branch_id;
    let input = ash_core::ItemId::new();
    app.followup(branch, input, "trusted parent input".into(), None)
        .await
        .unwrap();
    app.drain(owner).await.unwrap();
    let child = app
        .collaboration(owner, input)
        .await
        .unwrap()
        .create(
            ash_app::OperationId::new(),
            ash_app::CreateAgent {
                name: "child".into(),
                input: "fixture task".into(),
                profile: None,
                request_id: None,
            },
        )
        .await
        .unwrap();
    app.drain(owner).await.unwrap();
    let bot = ash_core::SessionId::new();
    app.create_bot(ash_app::CreateBot {
        id: bot,
        config: ash_app::BotConfiguration {
            name: "not an autonomous Goal driver".into(),
            model: None,
            profile: ash_app::BotProfile::builtin().unwrap(),
            allowed_projects: vec![],
            enabled: false,
        },
    })
    .await
    .unwrap();
    app.update_goal(
        bot,
        0,
        ash_app::GoalAction::Create {
            content: "Bot may retain Goal facts".into(),
        },
    )
    .await
    .unwrap();
    app.update_goal(bot, 1, ash_app::GoalAction::Activate {})
        .await
        .unwrap();
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version":22}),
    )
    .await;
    assert!(response(&mut socket, "init").await.get("error").is_none());
    for (id, session, revision) in [("child", child.agent_id, "0"), ("bot", bot, "2")] {
        send_rpc(&mut socket, id, "goal/arm", object!({"session_id":session,"expected_revision":revision,"policy":{"max_rounds":1,"max_stalled_rounds":1,"max_seconds":60}})).await;
        assert_eq!(
            response(&mut socket, id).await["error"]["data"]["kind"],
            "Forbidden"
        );
    }
    let spoof = ash_core::ItemId::new();
    send_rpc(&mut socket, "spoof", "session/send", object!({"branch_id":branch,"input_item_id":spoof,"input":{"content":[{"kind":"text","text":"not host authority"}]},"mode":"followup","in_reply_to":null,"origin":{"kind":"goal","revision":"2"}})).await;
    assert_eq!(
        response(&mut socket, "spoof").await["error"]["code"],
        -32602
    );
    assert!(matches!(
        app.item(spoof).await,
        Err(ash_core::AshError::App(ash_core::AppError::NotFound))
    ));
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}
