use super::{embedded, json, request, router};
use ash_app::{BotConfiguration, CreateBot};
use ash_core::SessionId;
use axum::http::StatusCode;
use axum::{body::Body, http::Request, Router};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn confirmed(
    router: &Router,
    method: &str,
    uri: &str,
    body: Value,
) -> axum::response::Response {
    router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .header("x-ash-confirm-script", "true")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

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
    let config = json!({"name":"Check", "enabled":false, "trigger":{"kind":"interval","seconds":60}, "action":{"kind":"prompt", "prompt":"hello"}});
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
    let runs = format!("{item}/runs");
    let page = request(&routes, "GET", &runs, Value::Null).await;
    assert_eq!(page.status(), StatusCode::OK);
    assert_eq!(json(page).await, json!({"runs": [], "next_before": null}));
    assert_eq!(
        request(&routes, "GET", &format!("{runs}?before=123"), Value::Null)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        request(&routes, "GET", &format!("{runs}/123"), Value::Null)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            &routes,
            "GET",
            &format!("/api/bots/{other}/schedules/{schedule}/runs"),
            Value::Null
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            &routes,
            "GET",
            &format!("/api/bots/{other}/schedules/{schedule}/runs/123"),
            Value::Null
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert!(request(&routes, "DELETE", &item, Value::Null)
        .await
        .status()
        .is_client_error());
    assert!(request(&routes, "PUT", &item, json!({"config":config}))
        .await
        .status()
        .is_client_error());
    let other_item = format!("/api/bots/{other}/schedules/{schedule}");
    let replacement = json!({"name":"Code", "enabled":false, "trigger":{"kind":"interval","seconds":120}, "action":{"kind":"code", "code":"echo hello", "timeout_seconds":45}});
    let update = json!({"config":replacement, "expected_revision":revision});
    assert_eq!(
        confirmed(&routes, "PUT", &other_item, update.clone())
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
    assert_eq!(
        request(&routes, "PUT", &item, update.clone())
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let response = confirmed(&routes, "PUT", &item, update.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let updated = json(response).await;
    assert_eq!(updated["config"]["action"]["code"], "echo hello");
    assert_eq!(updated["config"]["action"]["timeout_seconds"], json!(45));
    assert_eq!(
        updated["config"]["trigger"],
        json!({"kind":"interval","seconds":120})
    );
    let new_revision = updated["revision"].as_u64().unwrap();
    assert_ne!(new_revision, revision);
    assert_eq!(
        confirmed(&routes, "PUT", &item, update).await.status(),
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
    let prompt_update = json!({"config":config, "expected_revision":new_revision});
    let response = request(&routes, "PUT", &item, prompt_update).await;
    assert_eq!(response.status(), StatusCode::OK);
    let new_revision = json(response).await["revision"].as_u64().unwrap();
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
    for trigger in [
        json!({"kind":"once","at":4102444800000i64}),
        json!({"kind":"cron","expression":"0 9 * * *","timezone":"Asia/Shanghai"}),
    ] {
        let config = json!({"name":"Trigger", "enabled":false, "trigger":trigger, "action":{"kind":"prompt", "prompt":"hello"}});
        let response = request(&routes, "POST", &path, config.clone()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(json(response).await["config"], config);
    }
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
    let config = json!({"name":"Check", "enabled":false, "trigger":{"kind":"interval","seconds":60}, "action":{"kind":"prompt", "prompt":"hello"}});
    let mut invalid = config.clone();
    invalid["trigger"]["seconds"] = json!(0);
    assert!(request(&routes, "POST", &path, invalid)
        .await
        .status()
        .is_client_error());
    let mut invalid = config.clone();
    invalid["action"] = json!({"kind":"script", "script":"echo"});
    assert!(request(&routes, "POST", &path, invalid)
        .await
        .status()
        .is_client_error());
    let mut invalid = config.clone();
    invalid["action"] = json!({"kind":"code", "code":"echo", "timeout_seconds":0});
    assert!(confirmed(&routes, "POST", &path, invalid)
        .await
        .status()
        .is_client_error());
    let code = json!({"name":"Code", "enabled":false, "trigger":{"kind":"interval","seconds":60}, "action":{"kind":"code", "code":"echo hello"}});
    let mut legacy = code.clone();
    legacy["action"]["interpreter"] = json!("sh");
    assert!(confirmed(&routes, "POST", &path, legacy.clone())
        .await
        .status()
        .is_client_error());
    assert_eq!(
        request(&routes, "POST", &path, code.clone()).await.status(),
        StatusCode::FORBIDDEN
    );
    for value in ["false", "TRUE", "true, true"] {
        let response = routes
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(&path)
                    .header("content-type", "application/json")
                    .header("x-ash-confirm-script", value)
                    .body(Body::from(code.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let cross_origin = routes
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(&path)
                .header("content-type", "application/json")
                .header("host", "localhost:3000")
                .header("origin", "https://example.com")
                .header("x-ash-confirm-script", "true")
                .body(Body::from(code.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_origin.status(), StatusCode::FORBIDDEN);
    let mut enabled_code = code;
    enabled_code["enabled"] = json!(true);
    let response = confirmed(&routes, "POST", &path, enabled_code).await;
    assert_eq!(response.status(), StatusCode::OK);
    let code = json(response).await;
    assert_eq!(code["config"]["action"]["timeout_seconds"], json!(30));
    let item = format!("{path}/{}", code["id"].as_str().unwrap());
    assert!(confirmed(
        &routes,
        "PUT",
        &item,
        json!({"config":legacy,"expected_revision":code["revision"]})
    )
    .await
    .status()
    .is_client_error());
    let mut disabled = code["config"].clone();
    disabled["enabled"] = json!(false);
    let mut changed = disabled.clone();
    changed["action"]["code"] = json!("echo changed");
    assert_eq!(
        request(
            &routes,
            "PUT",
            &item,
            json!({"config":changed,"expected_revision":code["revision"]})
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &routes,
            "PUT",
            &item,
            json!({"config":disabled,"expected_revision":code["revision"]})
        )
        .await
        .status(),
        StatusCode::OK
    );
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
