//! The platform send must not repeat when only its durable outcome write fails.
use super::*;
use ash_agent::Profile;
use ash_app::{AppConfig, BotConfiguration, CreateBot, Models};
use ash_core::{
    ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, SessionId, StopReason,
    ToolCallId,
};
use axum::{routing::post, Router};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

const WAIT: Duration = Duration::from_secs(15);

struct ReplyModel;

impl ModelClient for ReplyModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, items) = request.context.current().unwrap();
        let events = if items
            .iter()
            .filter_map(|item| item.tool_call())
            .any(|call| call.name == "bot_reply")
        {
            vec![ModelEvent::Text("finished".into())]
        } else {
            let text = input.text();
            let request_id = text
                .split_once("<request request_id=\"")
                .unwrap()
                .1
                .split_once('"')
                .unwrap()
                .0;
            assert!(request.tools.iter().any(|tool| tool.name == "bot_reply"));
            vec![ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: "bot_reply".into(),
                arguments: json!({ "request_id": request_id, "message": "reply" }).to_string(),
            }]
        };
        Ok(Box::pin(futures::stream::iter(
            events
                .into_iter()
                .chain([ModelEvent::Stop(StopReason::EndTurn)])
                .map(Ok),
        )))
    }
}

#[derive(Clone, Default)]
struct ReplyGate {
    sends: Arc<AtomicUsize>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

async fn fake_feishu(gate: ReplyGate) -> (Feishu, JoinHandle<()>) {
    let router = Router::new()
        .route(
            "/open-apis/auth/v3/tenant_access_token/internal",
            post(|| async { Json(json!({ "code": 0, "tenant_access_token": "fixture-token" })) }),
        )
        .route(
            "/open-apis/im/v1/messages/{message}/reply",
            post(move |Json(body): Json<Value>| {
                let gate = gate.clone();
                async move {
                    assert_eq!(body["msg_type"], "text");
                    assert_eq!(
                        serde_json::from_str::<Value>(body["content"].as_str().unwrap()).unwrap(),
                        json!({ "text": "reply" })
                    );
                    gate.sends.fetch_add(1, Ordering::SeqCst);
                    gate.entered.notify_one();
                    gate.release.notified().await;
                    Json(json!({ "code": 0, "data": { "message_id": "fixture-receipt" } }))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let feishu = Feishu::at(Url::parse(&format!("http://{address}")).unwrap());
    (feishu, server)
}

#[tokio::test]
async fn outbox_retries_only_outcome_storage_after_a_successful_platform_send() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let models = Models::from_config(
        serde_json::from_value(json!({
            "providers": { "fixture": {
                "api_key": "unused-fixture-key",
                "models": { "model": { "protocol": "openai", "context_window": 200000 } }
            } }
        }))
        .unwrap(),
    )
    .unwrap()
    .with_client("fixture/model", Arc::new(ReplyModel))
    .unwrap();
    let app = Arc::new(
        App::open(
            AppConfig {
                data_dir: data.clone(),
                ..Default::default()
            },
            Arc::new(models),
        )
        .await
        .unwrap(),
    );
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let bot = SessionId::new();
    app.create_bot(CreateBot {
        id: bot,
        project_id: project.id,
        config: BotConfiguration {
            name: "Outbox regression".into(),
            profile: Profile::builtin("bot").unwrap(),
            model: Some("fixture/model".into()),
            enabled: true,
        },
    })
    .await
    .unwrap();
    let secret_env = format!("ASH_TEST_OUTBOX_SECRET_{bot}");
    std::env::set_var(&secret_env, "fixture-secret");
    app.save_channel(ChannelConfiguration {
        id: "feishu-outbox".into(),
        name: "Local Feishu fixture".into(),
        bot_id: bot,
        transport: ChannelTransport::Feishu {
            app_id: "fixture-app".into(),
            app_secret_env: secret_env.clone(),
            verification_token_env: "ASH_TEST_OUTBOX_UNUSED_VERIFICATION".into(),
            bot_open_id: "fixture-bot".into(),
        },
        conversation: "fixture-conversation".into(),
        allowed_senders: vec!["fixture-sender".into()],
        enabled: true,
    })
    .await
    .unwrap();

    let gate = ReplyGate::default();
    let (feishu, server) = fake_feishu(gate.clone()).await;
    let shutdown = CancellationToken::new();
    let state = WebState::new(app.clone(), shutdown.clone());
    let outbox = tokio::spawn(run_outbox(state, reqwest::Client::new(), feishu));
    let result = tokio::time::timeout(WAIT, async {
        app.receive_channel(
            "feishu-outbox".into(),
            ChannelInput {
                external_id: "fixture-original".into(),
                conversation: "fixture-conversation".into(),
                sender: "fixture-sender".into(),
                reply_context: None,
                input: Input::user("Please reply"),
            },
        )
        .await
        .unwrap();
        gate.entered.notified().await;
        let claimed = app.deliveries(Some(bot)).await.unwrap().remove(0);
        assert_eq!(claimed.state, DeliveryState::Sending);
        assert_eq!(claimed.attempts, 1);

        // A blocked platform must not prevent an independent local channel from sending.
        let local_bot = SessionId::new();
        app.create_bot(CreateBot {
            id: local_bot,
            project_id: project.id,
            config: BotConfiguration {
                name: "Independent".into(),
                profile: Profile::builtin("bot").unwrap(),
                model: Some("fixture/model".into()),
                enabled: true,
            },
        })
        .await
        .unwrap();
        app.save_channel(ChannelConfiguration {
            id: "independent".into(),
            name: "Independent".into(),
            bot_id: local_bot,
            transport: ChannelTransport::Local,
            conversation: "local".into(),
            allowed_senders: vec!["alice".into()],
            enabled: true,
        })
        .await
        .unwrap();
        app.receive_channel(
            "independent".into(),
            ChannelInput {
                external_id: "local-1".into(),
                conversation: "local".into(),
                sender: "alice".into(),
                reply_context: None,
                input: Input::user("reply"),
            },
        )
        .await
        .unwrap();
        loop {
            if app
                .deliveries(Some(local_bot))
                .await
                .unwrap()
                .iter()
                .any(|d| d.state == DeliveryState::Sent)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            app.deliveries(Some(bot)).await.unwrap()[0].state,
            DeliveryState::Sending
        );

        // The HTTP reply is held until claiming has committed and the trigger is installed.
        // A permanent trigger affects the App's SQLite connection, unlike a TEMP trigger.
        let database = rusqlite::Connection::open(data.join("ash.sqlite3")).unwrap();
        database
            .execute_batch(
                "CREATE TRIGGER reject_outcome_write BEFORE UPDATE OF state ON channel_deliveries
                 WHEN NEW.state IN ('sent','failed','unknown')
                 BEGIN SELECT RAISE(FAIL,'injected outcome storage failure'); END;",
            )
            .unwrap();
        gate.release.notify_one();
        // Keep the fault active across multiple write-retry intervals, without blocking SQLite.
        for _ in 0..2 {
            tokio::time::sleep(POLL_INTERVAL + Duration::from_millis(100)).await;
            let blocked = app.deliveries(Some(bot)).await.unwrap();
            assert_eq!(blocked.len(), 1);
            assert_eq!(blocked[0].id, claimed.id);
            assert_eq!(blocked[0].state, DeliveryState::Sending);
            assert_eq!(blocked[0].attempts, 1);
            assert_eq!(gate.sends.load(Ordering::SeqCst), 1);
        }
        database
            .execute_batch("DROP TRIGGER reject_outcome_write;")
            .unwrap();
        let sent = loop {
            let delivery = app.deliveries(Some(bot)).await.unwrap().remove(0);
            if delivery.state == DeliveryState::Sent {
                break delivery;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(sent.id, claimed.id);
        assert_eq!(sent.receipt.as_deref(), Some("fixture-receipt"));
        assert!(sent.error.is_none());
        assert_eq!(sent.attempts, 1);
        assert_eq!(gate.sends.load(Ordering::SeqCst), 1);
    })
    .await;

    shutdown.cancel();
    gate.release.notify_one();
    tokio::time::timeout(WAIT, outbox).await.unwrap().unwrap();
    server.abort();
    app.shutdown().await.unwrap();
    std::env::remove_var(secret_env);
    result.expect("outbox did not persist its original successful outcome after storage recovered");
}
