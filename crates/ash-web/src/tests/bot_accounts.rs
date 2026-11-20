use super::{embedded, json, request, router};
use ash_app::{BotConfiguration, CreateBot};
use ash_core::SessionId;
use axum::http::StatusCode;
use serde_json::{json, Value};

#[tokio::test]
async fn accounts_reject_retired_allowlists_and_do_not_expose_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let bot = SessionId::new();
    app.create_bot(CreateBot {
        id: bot,
        config: BotConfiguration {
            name: "Account fixture".into(),
            model: None,
            profile: ash_app::BotProfile::builtin().unwrap(),
            allowed_projects: vec![],
            enabled: false,
        },
    })
    .await
    .unwrap();
    let router = router(app.clone());
    let path = format!("/api/bots/{bot}/accounts");
    let list = || async { json(request(&router, "GET", &path, Value::Null).await).await };
    assert_eq!(list().await, json!({"accounts": []}));
    for transport in [
        json!({"kind": "feishu", "app_id": "cli_example"}),
        json!({"kind": "qq", "app_id": "qq-example"}),
        json!({"kind": "weixin", "bot_id": "wx-example"}),
    ] {
        let write = json!({"transport": transport, "credential": "test-only-credential"});
        let mut retired_allowlist = write.clone();
        retired_allowlist["allowed_senders"] = json!(["sender"]);
        assert_eq!(
            request(&router, "POST", &path, retired_allowlist)
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
        let saved = request(&router, "POST", &path, write.clone()).await;
        assert_eq!(saved.status(), StatusCode::OK);
        if transport["kind"] == "qq" {
            let mut retired = write;
            retired["qq_chat_scope"] = json!("group");
            assert_eq!(
                request(&router, "POST", &path, retired).await.status(),
                StatusCode::BAD_REQUEST
            );
        }
        let view = json!({"transport": transport, "credential_saved": true});
        assert_eq!(json(saved).await, view);
        assert!(list().await["accounts"].as_array().unwrap().contains(&view));
    }
    for method in ["POST", "DELETE"] {
        assert_eq!(
            request(
                &router,
                method,
                &format!("{path}/qq%3Aqq-example/sender-probe"),
                Value::Null
            )
            .await
            .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }
    let local = json!({"transport": {"kind": "local"}});
    assert_eq!(
        request(&router, "POST", &path, local).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert!(app.channels().await.unwrap().is_empty());
    let deleted = request(
        &router,
        "DELETE",
        &format!("{path}/feishu%3Acli_example"),
        Value::Null,
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    assert_eq!(list().await["accounts"].as_array().unwrap().len(), 2);
    app.shutdown().await.unwrap();
}
