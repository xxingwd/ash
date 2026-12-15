use super::*;
use ash_app::App;
use ash_core::{ModelClient, ModelRequest, ModelStream, ProtocolError, SessionId};
use axum::{
    body::{to_bytes, Body},
    http::{header, Request},
    response::Response,
};
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

struct UnusedModel;

impl ModelClient for UnusedModel {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        panic!("Bot management must not call the model")
    }
}

async fn request(router: &Router, method: &str, path: &str, body: Value) -> Response {
    router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn bot_rest_delete_requires_stopped_bot_and_current_revision() {
    let (app, _) = App::session_fixture(Arc::new(UnusedModel)).await.unwrap();
    let app = Arc::new(app);
    let router =
        routes(Router::new()).with_state(WebState::new(app.clone(), CancellationToken::new()));
    let id = SessionId::new();
    let response = request(
        &router,
        "POST",
        "/api/bots",
        json!({"id":id,"config":{
            "name":"fixture","model":null,"allowed_projects":[],"enabled":true
        }}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let path = format!("/api/bots/{id}");
    let original = format!("{path}?expected_revision=0");
    assert_eq!(
        request(&router, "DELETE", &original, Value::Null)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    app.stop(id).await.unwrap();
    let response = request(&router, "GET", &path, Value::Null).await;
    let bot: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(bot["configuration"]["enabled"], false);
    let revision = bot["revision"].as_str().unwrap();
    assert_ne!(revision, "0");
    assert_eq!(
        request(&router, "DELETE", &original, Value::Null)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let delete = format!("{path}?expected_revision={revision}");
    assert_eq!(
        request(&router, "DELETE", &delete, Value::Null)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(&router, "GET", &path, Value::Null).await.status(),
        StatusCode::NOT_FOUND
    );
    app.shutdown().await.unwrap();
}
