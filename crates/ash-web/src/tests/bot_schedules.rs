use super::{embedded, json, request, router};
use ash_app::{BotConfiguration, CreateBot};
use ash_core::SessionId;
use axum::http::StatusCode;
use serde_json::{json, Value};

#[tokio::test]
async fn schedules_support_scoped_crud_and_revision_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let bot = SessionId::new();
    let other = SessionId::new();
    for id in [bot, other] {
        app.create_bot(CreateBot {
            id,
            config: BotConfiguration {
                name: "Schedule fixture".into(),
                model: None,
                profile: ash_app::BotProfile::builtin().unwrap(),
                allowed_projects: vec![],
                enabled: false,
            },
        })
        .await
        .unwrap();
    }
    let routes = router(app.clone());
    let path = format!("/api/bots/{bot}/schedules");
    assert_eq!(
        json(request(&routes, "GET", &path, Value::Null).await).await,
        json!({"schedules": []})
    );
    let config = json!({"name":"Check", "enabled":false, "interval_seconds":60, "action":{"kind":"prompt", "prompt":"hello"}});
    let response = request(&routes, "POST", &path, config.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let created = json(response).await;
    assert_eq!(created["bot_id"], json!(bot));
    assert_eq!(created["config"], config);
    assert!(created["last_run"].is_null());
    assert!(created["running_at"].is_null());
    let schedule = created["id"].as_str().unwrap().to_owned();
    let revision = created["revision"].as_u64().unwrap();
    assert_eq!(
        json(request(&routes, "GET", &path, Value::Null).await).await["schedules"],
        json!([created])
    );
    let item = format!("{path}/{schedule}");
    assert!(request(&routes, "DELETE", &item, Value::Null)
        .await
        .status()
        .is_client_error());
    assert!(request(&routes, "PUT", &item, json!({"config":config}))
        .await
        .status()
        .is_client_error());
    let other_item = format!("/api/bots/{other}/schedules/{schedule}");
    let replacement = json!({"name":"Script", "enabled":false, "interval_seconds":120, "action":{"kind":"script", "script":"echo hello", "notify":"inject"}});
    let update = json!({"config":replacement, "expected_revision":revision});
    assert_eq!(
        request(&routes, "PUT", &other_item, update.clone())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            &routes,
            "DELETE",
            &format!("{other_item}?expected_revision={revision}"),
            Value::Null
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    let response = request(&routes, "PUT", &item, update.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let updated = json(response).await;
    assert_eq!(updated["config"], replacement);
    let new_revision = updated["revision"].as_u64().unwrap();
    assert_ne!(new_revision, revision);
    assert_eq!(
        request(&routes, "PUT", &item, update).await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(
            &routes,
            "DELETE",
            &format!("{item}?expected_revision={revision}"),
            Value::Null
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(
            &routes,
            "DELETE",
            &format!("{item}?expected_revision={new_revision}"),
            Value::Null
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        json(request(&routes, "GET", &path, Value::Null).await).await,
        json!({"schedules": []})
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn schedules_reject_invalid_requests_and_missing_bots() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let bot = SessionId::new();
    app.create_bot(CreateBot {
        id: bot,
        config: BotConfiguration {
            name: "Schedule fixture".into(),
            model: None,
            profile: ash_app::BotProfile::builtin().unwrap(),
            allowed_projects: vec![],
            enabled: false,
        },
    })
    .await
    .unwrap();
    let routes = router(app.clone());
    let path = format!("/api/bots/{bot}/schedules");
    let config = json!({"name":"Check", "enabled":false, "interval_seconds":60, "action":{"kind":"prompt", "prompt":"hello"}});
    let mut invalid = config.clone();
    invalid["interval_seconds"] = json!(0);
    assert!(request(&routes, "POST", &path, invalid)
        .await
        .status()
        .is_client_error());
    let mut invalid = config.clone();
    invalid["action"] = json!({"kind":"script", "script":"echo", "notify":"invalid"});
    assert!(request(&routes, "POST", &path, invalid)
        .await
        .status()
        .is_client_error());
    let script = json!({"name":"Script", "enabled":false, "interval_seconds":60, "action":{"kind":"script", "script":"echo hello"}});
    let response = request(&routes, "POST", &path, script).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(json(response).await["config"]["action"]["notify"], "none");
    assert_eq!(
        request(
            &routes,
            "GET",
            &format!("/api/bots/{}/schedules", SessionId::new()),
            Value::Null
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            &routes,
            "POST",
            &format!("/api/bots/{}/schedules", SessionId::new()),
            config
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            &routes,
            "DELETE",
            &format!("{path}/bad?expected_revision=0"),
            Value::Null
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    app.shutdown().await.unwrap();
}
