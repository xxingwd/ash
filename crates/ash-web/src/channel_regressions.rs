//! The platform send must not repeat when only its durable outcome write fails.
use super::*;
use ash_app::{App, AppConfig, BotConfiguration, CreateBot, Models};
use ash_core::{
    ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, SessionId, StopReason,
};
use axum::{extract::Path, routing::post, Json, Router};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::sync::Notify;

const WAIT: Duration = Duration::from_secs(15);

struct ReplyModel;

impl ModelClient for ReplyModel {
    fn stream(&self, _request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("reply".into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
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
            post(
                move |Path(message): Path<String>, Json(body): Json<Value>| {
                    let gate = gate.clone();
                    async move {
                        assert_eq!(body["msg_type"], "text");
                        assert_eq!(
                            serde_json::from_str::<Value>(body["content"].as_str().unwrap())
                                .unwrap(),
                            json!({ "text": "reply" })
                        );
                        if message == "fixture-original" {
                            gate.sends.fetch_add(1, Ordering::SeqCst);
                            gate.entered.notify_one();
                            gate.release.notified().await;
                        }
                        Json(json!({ "code": 0, "data": { "message_id": "fixture-receipt" } }))
                    }
                },
            ),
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
    let bot = SessionId::new();
    app.create_bot(CreateBot {
        id: bot,
        config: BotConfiguration {
            name: "Outbox regression".into(),
            profile: ash_app::BotProfile::builtin().unwrap(),
            allowed_projects: vec![],
            model: Some("fixture/model".into()),
            enabled: true,
        },
    })
    .await
    .unwrap();
    let (account, version) = save_test_account(
        &app,
        bot,
        ChannelTransport::Feishu {
            app_id: "fixture-app".into(),
        },
        "fixture-secret",
    )
    .await;
    let gate = ReplyGate::default();
    let (feishu, server) = fake_feishu(gate.clone()).await;
    let shutdown = CancellationToken::new();
    let state = WebState::new(app.clone(), shutdown.clone());
    let outbox = tokio::spawn(run_outbox(state, reqwest::Client::new(), feishu));
    let result = tokio::time::timeout(WAIT, async {
        app.receive_from_account(
            account.clone(),
            Some(version.clone()),
            ChannelInput {
                external_id: "fixture-original".into(),
                conversation: "p2p:fixture-sender".into(),
                sender: "fixture-sender".into(),
                reply_context: None,
                input: Input::user("Please reply"),
            },
            "Fixture conversation".into(),
        )
        .await
        .unwrap()
        .unwrap();
        gate.entered.notified().await;
        let claimed = app.deliveries(None).await.unwrap().remove(0);
        assert_eq!(claimed.state, DeliveryState::Sending);
        assert_eq!(claimed.attempts, 1);

        // A blocked send must not prevent a second native conversation from sending.
        app.receive_from_account(
            account,
            Some(version),
            ChannelInput {
                external_id: "independent-original".into(),
                conversation: "p2p:alice".into(),
                sender: "alice".into(),
                reply_context: None,
                input: Input::user("Please reply"),
            },
            "Independent conversation".into(),
        )
        .await
        .unwrap()
        .unwrap();
        loop {
            if app
                .deliveries(None)
                .await
                .unwrap()
                .iter()
                .any(|d| d.conversation == "p2p:alice" && d.state == DeliveryState::Sent)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            app.deliveries(None)
                .await
                .unwrap()
                .into_iter()
                .find(|d| d.id == claimed.id)
                .unwrap()
                .state,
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
            let blocked = app
                .deliveries(None)
                .await
                .unwrap()
                .into_iter()
                .find(|d| d.id == claimed.id)
                .unwrap();
            assert_eq!(blocked.state, DeliveryState::Sending);
            assert_eq!(blocked.attempts, 1);
            assert_eq!(gate.sends.load(Ordering::SeqCst), 1);
        }
        database
            .execute_batch("DROP TRIGGER reject_outcome_write;")
            .unwrap();
        let sent = loop {
            let delivery = app
                .deliveries(None)
                .await
                .unwrap()
                .into_iter()
                .find(|d| d.id == claimed.id)
                .unwrap();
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
    result.expect("outbox did not persist its original successful outcome after storage recovered");
}
