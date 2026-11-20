use super::*;
use ash_protocol::{Protocol, ANTHROPIC_VERSION};
use std::{collections::BTreeMap, sync::Mutex};

const DISCOVER: &str = "/api/settings/models/discover";

#[tokio::test]
async fn protocols_keep_their_authentication_and_pagination_when_discovering_models() {
    for protocol in [
        Protocol::Completions,
        Protocol::Responses,
        Protocol::AnthropicMessages,
    ] {
        let directory = tempfile::tempdir().unwrap();
        let app = settings_app(directory.path()).await;
        let remote = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = remote.local_addr().unwrap();
        let queries = Arc::new(Mutex::new(Vec::new()));
        let recorded = queries.clone();
        let server = tokio::spawn(async move {
            axum::serve(remote, Router::new().route("/provider/v1/models", get(
                move |headers: axum::http::HeaderMap, axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>| {
                    let recorded = recorded.clone();
                    async move {
                        match protocol {
                            Protocol::AnthropicMessages => {
                                assert_eq!(headers["x-api-key"], "explicit-fixture-key");
                                assert_eq!(headers["anthropic-version"], ANTHROPIC_VERSION);
                                assert!(!headers.contains_key(header::AUTHORIZATION));
                            }
                            Protocol::Completions | Protocol::Responses => {
                                assert_eq!(headers[header::AUTHORIZATION], "Bearer explicit-fixture-key");
                                assert!(!headers.contains_key("x-api-key"));
                                assert!(!headers.contains_key("anthropic-version"));
                            }
                        }
                        let next = query.contains_key("after_id");
                        recorded.lock().unwrap().push(query);
                        Json(if next {
                            object!({"data":[{"id":"b"},{"id":"a"}],"has_more":false})
                        } else {
                            // Only Anthropic follows this marker; OpenAI's envelope
                            // may contain extra fields but does not use this paging contract.
                            object!({"data":[{"id":"z"},{"id":"a"},{"id":"a"}],"has_more":true,"last_id":"cursor-1"})
                        })
                    }
                }
            ))).await.unwrap();
        });
        let response = request(
            &router(app.clone()),
            "POST",
            DISCOVER,
            object!({
                "provider":"test", "base_url":format!("http://{address}/provider/"),
                "api_key":"explicit-fixture-key", "protocol":protocol,
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let models = json(response).await;
        let queries = queries.lock().unwrap().clone();
        match protocol {
            Protocol::AnthropicMessages => {
                assert_eq!(models, object!([{"id":"a"},{"id":"b"},{"id":"z"}]));
                assert_eq!(
                    queries,
                    vec![
                        BTreeMap::from([("limit".into(), "1000".into())]),
                        BTreeMap::from([
                            ("limit".into(), "1000".into()),
                            ("after_id".into(), "cursor-1".into())
                        ]),
                    ]
                );
            }
            Protocol::Completions | Protocol::Responses => {
                assert_eq!(models, object!([{"id":"a"},{"id":"z"}]));
                assert_eq!(queries, vec![BTreeMap::new()]);
            }
        }
        server.abort();
        app.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn invalid_discovery_protocols_are_rejected_as_json_data_before_provider_lookup() {
    let directory = tempfile::tempdir().unwrap();
    let app = settings_app(directory.path()).await;
    let routes = router(app.clone());
    for (protocol, status) in [
        (object!("responses"), StatusCode::UNPROCESSABLE_ENTITY),
        (object!("gemini"), StatusCode::UNPROCESSABLE_ENTITY),
        (object!("OpenAI"), StatusCode::UNPROCESSABLE_ENTITY),
        (object!(""), StatusCode::UNPROCESSABLE_ENTITY),
        (object!(null), StatusCode::BAD_REQUEST),
        (object!(7), StatusCode::BAD_REQUEST),
    ] {
        let response = request(
            &routes,
            "POST",
            DISCOVER,
            object!({
                "provider":"missing-provider", "protocol":protocol,
            }),
        )
        .await;
        assert_eq!(response.status(), status, "protocol {protocol}");
    }
    for body in [
        object!({"provider":"test"}),
        object!({"provider":"test","protocol":"openai","extra":true}),
    ] {
        assert_eq!(
            request(&routes, "POST", DISCOVER, body).await.status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    // A valid protocol still reaches the old provider-key validation path.
    assert_eq!(
        request(
            &routes,
            "POST",
            DISCOVER,
            object!({"provider":"missing-provider","protocol":"openai"})
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn discovery_keeps_endpoint_validation_and_hides_remote_error_bodies() {
    let directory = tempfile::tempdir().unwrap();
    let app = settings_app(directory.path()).await;
    let routes = router(app.clone());
    for base in ["not a url", "file:///tmp", "http://user:secret@127.0.0.1"] {
        let response = request(
            &routes,
            "POST",
            DISCOVER,
            object!({"provider":"test","protocol":"openai-responses","base_url":base}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(!json(response).await["error"]
            .as_str()
            .unwrap()
            .contains("secret"));
    }
    let remote = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = remote.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            remote,
            Router::new().route(
                "/v1/models",
                get(|| async {
                    (
                        StatusCode::UNAUTHORIZED,
                        "remote body with private-fixture-key",
                    )
                }),
            ),
        )
        .await
        .unwrap();
    });
    let response = request(
        &routes,
        "POST",
        DISCOVER,
        object!({"provider":"test","protocol":"anthropic","base_url":format!("http://{address}")}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let error = json(response).await;
    assert!(error["error"].as_str().unwrap().contains("401"));
    assert!(!error["error"]
        .as_str()
        .unwrap()
        .contains("private-fixture-key"));
    server.abort();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn anthropic_discovery_rejects_missing_repeated_and_excessive_page_cursors() {
    for (marker, expected_requests, expected_error) in [
        ("missing", 1, "模型列表缺少分页标记"),
        ("repeated", 2, "模型列表分页过多"),
        ("advancing", 20, "模型列表分页过多"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let app = settings_app(directory.path()).await;
        let remote = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = remote.local_addr().unwrap();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let recorded = calls.clone();
        let server = tokio::spawn(async move {
            axum::serve(remote, Router::new().route("/v1/models", get(move || {
                let recorded = recorded.clone();
                async move {
                    let count = recorded.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Json(match marker {
                        "missing" => object!({"data":[], "has_more":true}),
                        "repeated" => object!({"data":[], "has_more":true,"last_id":"same"}),
                        _ => object!({"data":[], "has_more":true,"last_id":count.to_string()}),
                    })
                }
            }))).await.unwrap();
        });
        let response = request(&router(app.clone()), "POST", DISCOVER, object!({"provider":"test","protocol":"anthropic","base_url":format!("http://{address}")})).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(json(response).await["error"]
            .as_str()
            .unwrap()
            .contains(expected_error));
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            expected_requests
        );
        server.abort();
        app.shutdown().await.unwrap();
    }
}
