use super::*;
use ash_core::{ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, StopReason};
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use std::time::Duration;
use tower::ServiceExt;
struct TestModel;
impl ModelClient for TestModel {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        Ok(Box::pin(futures::stream::iter(vec![
            Ok(ModelEvent::Text("fixture reply".into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}
async fn embedded(directory: &std::path::Path) -> Arc<App> {
    embedded_model(directory, Arc::new(TestModel)).await
}
async fn embedded_model(directory: &std::path::Path, model: Arc<dyn ModelClient>) -> Arc<App> {
    let models = ash_app::Models::from_config(
        serde_json::from_value(serde_json::json!({ "providers":{ "test":{ "api_key":"fixture","models":{ "model":{ "protocol":"openai"} } } } }))
        .unwrap(),
    )
    .unwrap()
    .with_client("test/model", model)
    .unwrap();
    let app = Arc::new(
        App::open(
            ash_app::AppConfig {
                data_dir: directory.join("data"),
                ..Default::default()
            },
            Arc::new(models),
        )
        .await
        .unwrap(),
    );
    app.create_project(directory.into(), Some("fixture".into()))
        .await
        .unwrap();
    app
}
async fn request(router: &Router, method: &str, uri: &str, body: serde_json::Value) -> Response {
    router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}
#[tokio::test]
async fn workspace_preview_reads_registered_project_without_starting_sessions() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir(directory.path().join("src")).unwrap();
    std::fs::write(directory.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(directory.path().join("binary"), b"\0\xff").unwrap();
    let app = embedded(directory.path()).await;
    let router = router(app.clone());
    let uri = |name: &str, path: &str| {
        format!(
            "/api/workspace/{name}?directory={}&path={path}",
            directory.path().display()
        )
    };
    let tree = json(request(&router, "GET", &uri("tree", ""), serde_json::Value::Null).await).await;
    let source = tree["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "src")
        .unwrap();
    assert_eq!(source["directory"], true);
    let file = request(
        &router,
        "GET",
        &uri("file", "src/main.rs"),
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(
        file.headers()[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert_eq!(
        to_bytes(file.into_body(), 1024).await.unwrap(),
        "fn main() {}\n"
    );
    let binary = request(
        &router,
        "GET",
        &uri("file", "binary"),
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(
        binary.headers()[header::CONTENT_TYPE],
        "application/octet-stream"
    );
    assert_eq!(
        to_bytes(binary.into_body(), 1024).await.unwrap(),
        &b"\0\xff"[..]
    );
    assert_eq!(
        request(&router, "GET", &uri("file", "src"), serde_json::Value::Null)
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    let outside = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(outside.path(), "outside workspace").unwrap();
    let preview = request(
        &router,
        "GET",
        &uri("file", outside.path().to_str().unwrap()),
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(
        to_bytes(preview.into_body(), 1024).await.unwrap(),
        "outside workspace"
    );
    for (path, directory_entry) in [
        ("src", true),
        ("src/main.rs", false),
        (outside.path().to_str().unwrap(), false),
    ] {
        let metadata =
            json(request(&router, "GET", &uri("path", path), serde_json::Value::Null).await).await;
        assert_eq!(metadata["directory"], directory_entry);
        assert_eq!(
            metadata["path"],
            directory.path().join(path).to_str().unwrap()
        );
    }
    assert_eq!(
        request(
            &router,
            "GET",
            &uri("path", "missing"),
            serde_json::Value::Null
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    let unregistered = tempfile::tempdir().unwrap();
    let response = request(
        &router,
        "GET",
        &format!(
            "/api/workspace/tree?directory={}",
            unregistered.path().display()
        ),
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(app.sessions(None, None).await.unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn workspace_preview_rejects_fifo_without_blocking() {
    let directory = tempfile::tempdir().unwrap();
    let fifo = directory.path().join("pipe");
    assert!(tokio::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .await
        .unwrap()
        .success());
    let router = router(embedded(directory.path()).await);
    let uri = format!(
        "/api/workspace/file?directory={}&path=pipe",
        directory.path().display()
    );
    let response = tokio::time::timeout(
        Duration::from_secs(1),
        request(&router, "GET", &uri, serde_json::Value::Null),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn workspace_git_diff_distinguishes_staged_deleted_and_new_files() {
    let directory = tempfile::tempdir().unwrap();
    async fn git(directory: &std::path::Path, args: &[&str]) {
        assert!(tokio::process::Command::new("git")
            .current_dir(directory)
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .unwrap()
            .success());
    }
    git(directory.path(), &["init"]).await;
    std::fs::write(directory.path().join("file.txt"), "before\n").unwrap();
    std::fs::write(directory.path().join("deleted.txt"), "deleted\n").unwrap();
    std::fs::create_dir(directory.path().join("removed")).unwrap();
    std::fs::write(
        directory.path().join("removed/file.txt"),
        "removed directory\n",
    )
    .unwrap();
    git(directory.path(), &["add", "."]).await;
    git(
        directory.path(),
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-m",
            "fixture",
        ],
    )
    .await;
    std::fs::write(directory.path().join("file.txt"), "staged\n").unwrap();
    git(directory.path(), &["add", "file.txt"]).await;
    std::fs::write(directory.path().join("file.txt"), "working\n").unwrap();
    std::fs::remove_file(directory.path().join("deleted.txt")).unwrap();
    std::fs::remove_dir_all(directory.path().join("removed")).unwrap();
    std::fs::write(directory.path().join("new.txt"), "new\n").unwrap();
    let router = router(embedded(directory.path()).await);
    let uri = |path: &str, staged: bool| {
        format!(
            "/api/workspace/git/diff?directory={}&path={path}&staged={staged}",
            directory.path().display()
        )
    };
    for (path, staged, expected) in [
        ("file.txt", true, "+staged"),
        ("file.txt", false, "+working"),
        ("deleted.txt", false, "-deleted"),
        ("removed/file.txt", false, "-removed directory"),
        ("new.txt", false, "+new"),
    ] {
        let response = request(&router, "GET", &uri(path, staged), serde_json::Value::Null).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(json(response).await["diff"]
            .as_str()
            .unwrap()
            .contains(expected));
    }
    let response = request(
        &router,
        "POST",
        "/api/workspace/edit-diff",
        serde_json::json!({ "directory": directory.path(), "path":"file.txt", "edits":[{ "oldText":"before\n", "newText":"after\n"} ]}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let diff = json(response).await;
    assert!(diff["diff"].as_str().unwrap().contains("+after"));
    assert_eq!(
        std::fs::read_to_string(directory.path().join("file.txt")).unwrap(),
        "working\n"
    );
    // Porcelain paths are repository-relative even when the project is a nested folder.
    let nested = directory.path().join("nested");
    std::fs::create_dir(&nested).unwrap();
    std::fs::write(nested.join("untracked.txt"), "nested new\n").unwrap();
    let nested_router = super::router(embedded(&nested).await);
    let status = json(
        request(
            &nested_router,
            "GET",
            &format!("/api/workspace/git?directory={}", nested.display()),
            serde_json::Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(status["root"], directory.path().to_str().unwrap());
    assert!(status["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|file| file["path"] == "nested/untracked.txt"));
    let uri = format!(
        "/api/workspace/git/diff?directory={}&path={}",
        nested.display(),
        directory.path().join("file.txt").display()
    );
    let response = request(&nested_router, "GET", &uri, serde_json::Value::Null).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(json(response).await["diff"]
        .as_str()
        .unwrap()
        .contains("+working"));
    let external_project = tempfile::tempdir().unwrap();
    let independent = super::router(embedded(external_project.path()).await);
    let status = json(
        request(
            &independent,
            "GET",
            &format!(
                "/api/workspace/git?directory={}&path={}",
                external_project.path().display(),
                directory.path().display()
            ),
            serde_json::Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(status["root"], directory.path().to_str().unwrap());
    let response = request(
        &independent,
        "GET",
        &format!(
            "/api/workspace/git/diff?directory={}&path={}",
            external_project.path().display(),
            directory.path().join("file.txt").display()
        ),
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(json(response).await["diff"]
        .as_str()
        .unwrap()
        .contains("+working"));
}

#[tokio::test]
async fn workspace_git_history_lists_commits_and_returns_diffs() {
    let directory = tempfile::tempdir().unwrap();
    async fn git(directory: &std::path::Path, args: &[&str]) {
        assert!(tokio::process::Command::new("git")
            .current_dir(directory)
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .unwrap()
            .success());
    }
    async fn commit(directory: &std::path::Path, message: &str) {
        git(
            directory,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-m",
                message,
            ],
        )
        .await;
    }
    git(directory.path(), &["init"]).await;
    std::fs::write(directory.path().join("root.txt"), "root\n").unwrap();
    git(directory.path(), &["add", "."]).await;
    commit(directory.path(), "root commit").await;
    git(directory.path(), &["checkout", "-b", "side"]).await;
    std::fs::write(directory.path().join("side.txt"), "side\n").unwrap();
    git(directory.path(), &["add", "side.txt"]).await;
    commit(directory.path(), "side commit").await;
    git(directory.path(), &["checkout", "-"]).await;
    std::fs::write(directory.path().join("main.txt"), "main\n").unwrap();
    git(directory.path(), &["add", "main.txt"]).await;
    commit(directory.path(), "main commit").await;
    git(
        directory.path(),
        &["merge", "--no-ff", "side", "-m", "merge commit"],
    )
    .await;
    let routes = router(embedded(directory.path()).await);
    let log = |limit: usize| {
        format!(
            "/api/workspace/git/log?directory={}&limit={limit}",
            directory.path().display()
        )
    };
    let page = json(request(&routes, "GET", &log(2), serde_json::Value::Null).await).await;
    assert_eq!(page["commits"].as_array().unwrap().len(), 2);
    assert_eq!(page["has_more"], true);
    let merge = page["commits"][0].clone();
    assert_eq!(merge["subject"], "merge commit");
    assert_eq!(merge["parents"].as_array().unwrap().len(), 2);
    let all = json(request(&routes, "GET", &log(10), serde_json::Value::Null).await).await;
    let commits = all["commits"].as_array().unwrap();
    assert_eq!(commits.len(), 4);
    assert_eq!(all["has_more"], false);
    assert!(commits.last().unwrap()["parents"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(commits.iter().any(|commit| commit["refs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|name| name.as_str().unwrap().contains("HEAD"))));
    let hash = merge["hash"].as_str().unwrap();
    let detail = json(
        request(
            &routes,
            "GET",
            &format!(
                "/api/workspace/git/commit?directory={}&hash={hash}",
                directory.path().display()
            ),
            serde_json::Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(detail["commit"]["hash"], hash);
    assert!(detail["diff"].as_str().unwrap().contains("+side"));
    let invalid = request(
        &routes,
        "GET",
        &format!(
            "/api/workspace/git/commit?directory={}&hash=--all",
            directory.path().display()
        ),
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    let missing = request(
        &routes,
        "GET",
        &format!(
            "/api/workspace/git/commit?directory={}&hash=deadbeef",
            directory.path().display()
        ),
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json(missing).await["error"], "无法预览：找不到提交");
    let empty = tempfile::tempdir().unwrap();
    git(empty.path(), &["init"]).await;
    let empty_router = router(embedded(empty.path()).await);
    let history = json(
        request(
            &empty_router,
            "GET",
            &format!(
                "/api/workspace/git/log?directory={}",
                empty.path().display()
            ),
            serde_json::Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(history["commits"], serde_json::json!([]));
    assert_eq!(history["has_more"], false);
}

async fn settings_app(data: &std::path::Path) -> Arc<App> {
    std::fs::write(data.join("model.yaml"), "providers:\n  test:\n    api_key: private-fixture-key\n    models:\n      model: {protocol: openai, context_window: 8192}\n").unwrap();
    Arc::new(
        App::load(ash_app::AppConfig {
            data_dir: data.into(),
            ..Default::default()
        })
        .await
        .unwrap(),
    )
}

#[tokio::test]
async fn model_settings_hide_and_preserve_keys_and_reject_invalid_replacements() {
    let data = tempfile::tempdir().unwrap();
    let app = settings_app(data.path()).await;
    let routes = router(app.clone());
    let response = request(
        &routes,
        "GET",
        "/api/settings/models",
        serde_json::Value::Null,
    )
    .await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["test"]["has_api_key"], true);
    assert!(value["test"].get("api_key").is_none());
    assert!(!String::from_utf8_lossy(&body).contains("private-fixture-key"));
    let configuration = serde_json::json!({ "providers":{ "test":{ "api_key":null,"base_url":"http://localhost:1234","models":{ "model":{ "protocol":"openai-responses","endpoint":"https://example.test/v1/responses","context_window":16000,"options":{ "reasoning":{ "effort":"high"} } } } } } });
    assert_eq!(
        request(
            &routes,
            "PUT",
            "/api/settings/models",
            configuration.clone()
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    let saved = app.model_configuration().await.unwrap();
    assert_eq!(
        saved.providers["test"].api_key.as_deref(),
        Some("private-fixture-key")
    );
    assert_eq!(
        saved.providers["test"].models["model"].context_window,
        Some(16000)
    );
    assert_eq!(
        saved.providers["test"].models["model"].endpoint.as_deref(),
        Some("https://example.test/v1/responses")
    );
    let before = std::fs::read(data.path().join("model.yaml")).unwrap();
    let mut invalid = configuration.clone();
    invalid["providers"]["test"]["models"]["model"]["endpoint"] = serde_json::json!("not-a-url");
    assert_eq!(
        request(&routes, "PUT", "/api/settings/models", invalid.clone())
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        std::fs::read(data.path().join("model.yaml")).unwrap(),
        before
    );
    let mut invalid = configuration;
    invalid["providers"]["test"]["models"]["model"]["context_window"] = serde_json::json!(0);
    assert_eq!(
        request(&routes, "PUT", "/api/settings/models", invalid)
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        std::fs::read(data.path().join("model.yaml")).unwrap(),
        before
    );
    app.shutdown().await.unwrap();
    let restarted = App::load(ash_app::AppConfig {
        data_dir: data.path().into(),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(
        restarted.model_configuration().await.unwrap().providers["test"].models["model"]
            .context_window,
        Some(16000)
    );
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn extension_settings_persist_and_reject_invalid_server_names() {
    let data = tempfile::tempdir().unwrap();
    let app = settings_app(data.path()).await;
    let routes = router(app.clone());
    let configuration = serde_json::json!({ "mcp_servers":[{ "name":"offline","command":"unused","args":[],"env":{ "TEST":"value"} ,"enabled":false} ],"disabled_skills":["fixture-skill"]});
    assert_eq!(
        request(
            &routes,
            "PUT",
            "/api/settings/extensions",
            configuration.clone()
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    let response = request(
        &routes,
        "GET",
        "/api/settings/extensions",
        serde_json::Value::Null,
    )
    .await;
    let value: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(value, configuration);
    let mut invalid = configuration;
    invalid["mcp_servers"][0]["name"] = serde_json::json!("invalid/name");
    assert_eq!(
        request(&routes, "PUT", "/api/settings/extensions", invalid)
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_discovery_uses_saved_credentials_and_returns_sorted_unique_ids() {
    let data = tempfile::tempdir().unwrap();
    let app = settings_app(data.path()).await;
    let remote = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = remote.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            remote,
            Router::new().route(
                "/v1/models",
                get(|headers: axum::http::HeaderMap| async move {
                    assert_eq!(headers[header::AUTHORIZATION], "Bearer private-fixture-key");
                    Json(serde_json::json!({ "data":[{ "id":"z"} ,{ "id":"a"} ,{ "id":"a"} ]}))
                }),
            ),
        )
        .await
        .unwrap();
    });
    let response = request(
        &router(app),
        "POST",
        "/api/settings/models/discover",
        serde_json::json!({ "provider":"test","base_url":format!("http://{address}"),"api_key":null,"protocol":"openai"}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let value: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(value, serde_json::json!([{ "id":"a"} ,{ "id":"z"} ]));
    server.abort();
}

async fn json(response: Response) -> serde_json::Value {
    serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap()
}

use futures::{SinkExt, StreamExt};
use serde_json::{json as object, Value};
type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
async fn send_rpc(socket: &mut Socket, id: &str, method: &str, params: Value) {
    socket
        .send(tokio_tungstenite::tungstenite::Message::Text(
            object!({ "jsonrpc":"2.0","id":id,"method":method,"params":params})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
}
async fn next_json(socket: &mut Socket) -> Value {
    let message = tokio::time::timeout(Duration::from_secs(10), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}
async fn response(socket: &mut Socket, id: &str) -> Value {
    loop {
        let message = next_json(socket).await;
        if message["id"] == id {
            return message;
        }
    }
}
async fn rpc_server(app: Arc<App>) -> (Socket, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, router(app)).await.unwrap();
    });
    let (socket, _) = tokio_tungstenite::connect_async(format!("ws://{address}/rpc"))
        .await
        .unwrap();
    (socket, server)
}
async fn subscription_snapshot(socket: &mut Socket, subscription: &Value) -> Value {
    loop {
        let item = next_json(socket).await;
        if item["method"] == "snapshot" && item["params"]["subscription_id"] == *subscription {
            return item["params"]["snapshot"].clone();
        }
    }
}
#[tokio::test]
async fn model_default_rpcs_require_method_specific_parameters_and_preserve_error_codes() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let project = app.projects().await.unwrap()[0].id;
    let session = ash_core::SessionId::new();
    app.create_session(session, project, None, None)
        .await
        .unwrap();
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version":12}),
    )
    .await;
    assert!(response(&mut socket, "init").await.get("error").is_none());
    for (method, params) in [
        ("model/setDefault", object!({})),
        ("model/setDefault", object!({"model":null})),
        (
            "model/setDefault",
            object!({"model":"test/model","session_id":session}),
        ),
        ("model/setChildDefault", object!({})),
        ("model/setChildDefault", object!({"model":7})),
        ("model/defaults", object!({"current":"test/model"})),
        (
            "session/setModel",
            object!({"model":"test/model","expected_revision":"0"}),
        ),
        (
            "session/setModel",
            object!({"session_id":session,"model":"test/model"}),
        ),
        (
            "session/setModel",
            object!({"session_id":session,"expected_revision":"0"}),
        ),
        (
            "session/setModel",
            object!({"session_id":session,"model":"test/model","expected_revision":0}),
        ),
        (
            "session/setModel",
            object!({"session_id":session,"model":"test/model","expected_revision":"bad"}),
        ),
    ] {
        send_rpc(&mut socket, "invalid", method, params).await;
        let result = response(&mut socket, "invalid").await;
        assert_eq!(result["error"]["code"], -32602, "{method}: {result}");
    }
    send_rpc(
        &mut socket,
        "child",
        "model/setChildDefault",
        object!({"model":"test/model"}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "child").await["result"],
        serde_json::Value::Null
    );
    send_rpc(&mut socket, "defaults", "model/defaults", object!({})).await;
    assert_eq!(
        response(&mut socket, "defaults").await["result"],
        object!({"model":"test/model","child_model":"test/model"})
    );
    send_rpc(
        &mut socket,
        "clear",
        "model/setChildDefault",
        object!({"model":null}),
    )
    .await;
    assert!(response(&mut socket, "clear").await.get("error").is_none());
    send_rpc(&mut socket, "defaults", "model/defaults", object!({})).await;
    assert_eq!(
        response(&mut socket, "defaults").await["result"],
        object!({"model":"test/model","child_model":null})
    );
    for method in ["model/setDefault", "model/setChildDefault"] {
        send_rpc(
            &mut socket,
            "missing",
            method,
            object!({"model":"test/missing"}),
        )
        .await;
        let result = response(&mut socket, "missing").await;
        assert_eq!(result["error"]["code"], -32000);
        assert_eq!(result["error"]["data"]["kind"], "InvalidParams");
    }
    send_rpc(
        &mut socket,
        "stale",
        "session/setModel",
        object!({"session_id":session,"model":"test/model","expected_revision":"999"}),
    )
    .await;
    let result = response(&mut socket, "stale").await;
    assert_eq!(result["error"]["code"], -32000);
    assert_eq!(result["error"]["data"]["kind"], "Conflict");
    send_rpc(&mut socket, "missing-session", "session/setModel", object!({"session_id":ash_core::SessionId::new(),"model":"test/model","expected_revision":"0"})).await;
    assert_eq!(
        response(&mut socket, "missing-session").await["error"]["data"]["kind"],
        "NotFound"
    );
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn project_order_and_model_preferences_persist_without_broadcasting() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let first = app.projects().await.unwrap()[0].id;
    let second_dir = dir.path().join("aaa-second");
    std::fs::create_dir(&second_dir).unwrap();
    let second = app.create_project(second_dir, None).await.unwrap().id;
    let (mut writer, writer_server) = rpc_server(app.clone()).await;
    let (mut observer, observer_server) = rpc_server(app.clone()).await;
    for socket in [&mut writer, &mut observer] {
        send_rpc(
            socket,
            "init",
            "initialize",
            object!({"protocol_version":12}),
        )
        .await;
        assert!(response(socket, "init").await.get("error").is_none());
    }
    send_rpc(
        &mut observer,
        "sub",
        "subscription/subscribe",
        object!({"scope":{"kind":"projects"}}),
    )
    .await;
    let subscribed = response(&mut observer, "sub").await;
    let snapshot =
        subscription_snapshot(&mut observer, &subscribed["result"]["subscription_id"]).await;
    assert_eq!(snapshot["projects"][0]["id"], first.to_string());
    assert_eq!(snapshot["projects"][1]["id"], second.to_string());

    send_rpc(
        &mut writer,
        "move",
        "project/reorder",
        object!({"project_id":second,"before_project_id":first}),
    )
    .await;
    assert_eq!(
        next_json(&mut writer).await,
        object!({"jsonrpc":"2.0","id":"move","result":null})
    );
    send_rpc(&mut observer, "list", "project/list", object!({})).await;
    let listed = next_json(&mut observer).await;
    assert_eq!(
        listed["id"], "list",
        "No reorder event precedes the next response"
    );
    assert_eq!(listed["result"][0]["id"], second.to_string());

    send_rpc(
        &mut writer,
        "default",
        "model/setDefault",
        object!({"model":"test/model"}),
    )
    .await;
    assert_eq!(next_json(&mut writer).await["id"], "default");
    let web = router(app.clone());
    let saved = request(
        &web,
        "PUT",
        "/api/settings/models",
        object!({
            "providers":{"test":{"api_key":"fixture","models":{
                "model":{"protocol":"openai"},"added":{"protocol":"openai"}
            }}}
        }),
    )
    .await;
    assert_eq!(saved.status(), StatusCode::NO_CONTENT);
    send_rpc(
        &mut observer,
        "models",
        "model/list",
        object!({"current":null}),
    )
    .await;
    let models = next_json(&mut observer).await;
    assert_eq!(
        models["id"], "models",
        "Default and catalog changes do not broadcast"
    );
    assert_eq!(models["result"]["current"], "test/model");
    assert!(models["result"]["choices"]
        .as_array()
        .unwrap()
        .iter()
        .any(|choice| choice["id"] == "test/added"));

    send_rpc(
        &mut observer,
        "reload",
        "subscription/subscribe",
        object!({"scope":{"kind":"projects"}}),
    )
    .await;
    let subscribed = response(&mut observer, "reload").await;
    let snapshot =
        subscription_snapshot(&mut observer, &subscribed["result"]["subscription_id"]).await;
    assert_eq!(snapshot["projects"][0]["id"], second.to_string());
    writer.close(None).await.unwrap();
    observer.close(None).await.unwrap();
    writer_server.abort();
    observer_server.abort();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn websocket_snapshot_precedes_changes_and_send_returns_only_null() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let project = app.projects().await.unwrap()[0].id;
    let id = ash_core::SessionId::new();
    app.create_session(id, project, None, None).await.unwrap();
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "old-init",
        "initialize",
        object!({"protocol_version":11}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "old-init").await["error"]["code"],
        -32602
    );
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({ "protocol_version":12}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "init").await["result"]["protocol_version"],
        12
    );
    send_rpc(
        &mut socket,
        "sub",
        "subscription/subscribe",
        object!({ "scope":{ "kind":"session","session_id":id} }),
    )
    .await;
    let reply = response(&mut socket, "sub").await;
    let subscription = reply["result"]["subscription_id"].clone();
    assert!(reply["result"].get("snapshot").is_none());
    let snapshot = subscription_snapshot(&mut socket, &subscription).await;
    assert_eq!(snapshot["sessions"][0]["revision"], "0");
    let input = ash_core::MessageId::new();
    let params = object!({ "mode":"followup", "branch_id":app.session(id).await.unwrap().session.selected_branch_id,"message_id":input,"input":{ "content":[{ "kind":"text","text":"hello"} ]} });
    send_rpc(&mut socket, "send", "session/send", params.clone()).await;
    let sent = response(&mut socket, "send").await;
    assert_eq!(sent["result"], Value::Null);
    assert!(sent["error"].is_null());
    app.drain(id).await.unwrap();
    send_rpc(&mut socket, "again", "session/send", params).await;
    assert_eq!(response(&mut socket, "again").await["result"], Value::Null);
    send_rpc(
        &mut socket,
        "sub2",
        "subscription/subscribe",
        object!({ "scope":{ "kind":"session","session_id":id} }),
    )
    .await;
    let reply = response(&mut socket, "sub2").await;
    let snapshot = subscription_snapshot(&mut socket, &reply["result"]["subscription_id"]).await;
    assert_eq!(snapshot["messages"].as_array().unwrap().len(), 2);
    assert_ne!(reply["result"]["subscription_id"], subscription);
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn input_rpc_requires_a_mode_and_batch_reads_only_inputs_from_the_requested_session() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let project = app.projects().await.unwrap()[0].id;
    let session = ash_core::SessionId::new();
    app.create_session(session, project, None, None)
        .await
        .unwrap();
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version":12}),
    )
    .await;
    response(&mut socket, "init").await;
    let input = ash_core::MessageId::new();
    let mut params = object!({"branch_id":branch,"message_id":input,"input":{"content":[{"kind":"text","text":"background"}]}});
    send_rpc(&mut socket, "missing", "session/send", params.clone()).await;
    assert_eq!(
        response(&mut socket, "missing").await["error"]["code"],
        -32602
    );
    params["mode"] = object!("inject");
    send_rpc(&mut socket, "inject", "session/send", params.clone()).await;
    assert_eq!(response(&mut socket, "inject").await["result"], Value::Null);
    assert!(app
        .session(session)
        .await
        .unwrap()
        .active_message_id
        .is_none());
    params["mode"] = object!("followup");
    send_rpc(&mut socket, "conflict", "session/send", params).await;
    assert_eq!(
        response(&mut socket, "conflict").await["error"]["data"]["kind"],
        "Conflict"
    );
    send_rpc(
        &mut socket,
        "read",
        "session/inputs",
        object!({"session_id":session,"input_ids":[input]}),
    )
    .await;
    let messages = response(&mut socket, "read").await["result"].clone();
    assert_eq!(messages[0]["id"], input.to_string());
    assert_eq!(messages[0]["mode"], "inject");
    assert_eq!(messages[0]["parts"][0]["body"]["text"], "background");
    let other = ash_core::SessionId::new();
    app.create_session(other, project, None, None)
        .await
        .unwrap();
    send_rpc(
        &mut socket,
        "foreign",
        "session/inputs",
        object!({"session_id":other,"input_ids":[input]}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "foreign").await["error"]["data"]["kind"],
        "Forbidden"
    );
    send_rpc(
        &mut socket,
        "oversized",
        "session/inputs",
        object!({"session_id":session,"input_ids":vec![input;33]}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "oversized").await["error"]["data"]["kind"],
        "Conflict"
    );
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn archive_rpc_uses_the_explicit_action_and_rejects_legacy_marks() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let project = app.projects().await.unwrap()[0].id;
    let session = ash_core::SessionId::new();
    app.create_session(session, project, None, None)
        .await
        .unwrap();
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version":12}),
    )
    .await;
    assert!(response(&mut socket, "init").await["error"].is_null());
    send_rpc(
        &mut socket,
        "archive",
        "session/setArchived",
        object!({"session_id":session,"archived":true,"expected_revision":"0"}),
    )
    .await;
    let archived = response(&mut socket, "archive").await;
    assert!(archived["error"].is_null(), "{archived}");
    assert!(app.session(session).await.unwrap().session.archived);
    send_rpc(
        &mut socket,
        "legacy",
        "session/setMark",
        object!({"session_id":session,"mark":"archived","value":false,"expected_revision":"1"}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "legacy").await["error"]["code"],
        -32601
    );
    assert!(app.session(session).await.unwrap().session.archived);
    send_rpc(
        &mut socket,
        "legacy-fields",
        "session/setArchived",
        object!({"session_id":session,"mark":"archived","value":false,"expected_revision":"1"}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "legacy-fields").await["error"]["code"],
        -32602
    );
    send_rpc(
        &mut socket,
        "unarchive",
        "session/setArchived",
        object!({"session_id":session,"archived":false,"expected_revision":"1"}),
    )
    .await;
    assert!(response(&mut socket, "unarchive").await["error"].is_null());
    assert!(!app.session(session).await.unwrap().session.archived);
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn history_limits_bound_snapshots_pages_and_branch_replacements_over_rpc() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let project = app.projects().await.unwrap()[0].id;
    let session = ash_core::SessionId::new();
    app.create_session(session, project, None, None)
        .await
        .unwrap();
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    for _ in 0..6 {
        app.followup(branch, ash_core::MessageId::new(), "hello".into(), None)
            .await
            .unwrap();
        app.drain(session).await.unwrap();
    }
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version":12}),
    )
    .await;
    response(&mut socket, "init").await;
    for limit in [0, 21] {
        send_rpc(
            &mut socket,
            "invalid",
            "subscription/subscribe",
            object!({
                "scope":{"kind":"session","session_id":session}, "history_limit":limit
            }),
        )
        .await;
        assert_eq!(
            response(&mut socket, "invalid").await["error"]["code"],
            -32602
        );
    }
    send_rpc(
        &mut socket,
        "sub",
        "subscription/subscribe",
        object!({
            "scope":{"kind":"session","session_id":session}, "history_limit":5
        }),
    )
    .await;
    let subscription = response(&mut socket, "sub").await["result"]["subscription_id"].clone();
    let snapshot = subscription_snapshot(&mut socket, &subscription).await;
    assert_eq!(
        snapshot["history"]["message_ids"].as_array().unwrap().len(),
        5
    );
    for limit in [0, 21] {
        send_rpc(
            &mut socket,
            "invalid",
            "session/history",
            object!({
                "subscription_id":subscription, "request_id":"invalid", "branch_id":branch,
                "position":{"kind":"latest"}, "limit":limit
            }),
        )
        .await;
        assert_eq!(
            response(&mut socket, "invalid").await["error"]["code"],
            -32602
        );
    }
    send_rpc(
        &mut socket,
        "read",
        "session/history",
        object!({
            "subscription_id":subscription, "request_id":"older", "branch_id":branch,
            "position":{"kind":"before","message_id":snapshot["history"]["before"]}, "limit":2
        }),
    )
    .await;
    let mut accepted = false;
    let mut page = None;
    while !accepted || page.is_none() {
        let packet = next_json(&mut socket).await;
        if packet["id"] == "read" {
            assert_eq!(packet["result"], Value::Null);
            assert!(packet.get("error").is_none());
            accepted = true;
        } else if packet["method"] == "page" {
            page = Some(packet["params"]["page"].clone());
        }
    }
    let page = page.unwrap();
    assert_eq!(page["messages"].as_array().unwrap().len(), 2);
    assert_eq!(
        snapshot["messages"][0]["parent_id"],
        page["messages"][1]["id"]
    );

    let head = serde_json::from_value(snapshot["history"]["path_head"].clone()).unwrap();
    let revision = app.session(session).await.unwrap().session.revision;
    app.fork(session, ash_core::BranchId::new(), Some(head), revision)
        .await
        .unwrap();
    let replacement = subscription_snapshot(&mut socket, &subscription).await;
    assert_eq!(
        replacement["history"]["message_ids"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    assert_ne!(
        replacement["history"]["branch_id"],
        snapshot["history"]["branch_id"]
    );
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn jsonrpc_parse_errors_batches_and_notifications_obey_standard_envelopes() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let (mut socket, server) = rpc_server(app.clone()).await;
    socket
        .send(tokio_tungstenite::tungstenite::Message::Text("{".into()))
        .await
        .unwrap();
    assert_eq!(next_json(&mut socket).await["error"]["code"], -32700);
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({ "protocol_version":12}),
    )
    .await;
    response(&mut socket, "init").await;
    let batch = object!([{ "jsonrpc":"2.0","method":"project/create","params":{ "directory":"/must-not-be-created"} } ,{ "jsonrpc":"2.0","id":1,"method":"project/list"} ,{ "jsonrpc":"2.0","id":"unknown","method":"missing"} ]);
    socket
        .send(tokio_tungstenite::tungstenite::Message::Text(
            batch.to_string().into(),
        ))
        .await
        .unwrap();
    let result = next_json(&mut socket).await;
    assert_eq!(result.as_array().unwrap().len(), 2);
    assert_eq!(result[0]["id"], 1);
    assert_eq!(result[1]["error"]["code"], -32601);
    assert_eq!(app.projects().await.unwrap().len(), 1);
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}
#[test]
fn generated_types_match_checked_in_browser_contract() {
    let actual = include_str!("../../../web/src/protocol.ts");
    let expected = crate::export_protocol_types();
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut formatter = Command::new(if cfg!(windows) { "npm.cmd" } else { "npm" })
        .args([
            "exec",
            "--",
            "vp",
            "fmt",
            "--stdin-filepath",
            "src/protocol.ts",
        ])
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../web"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    formatter
        .stdin
        .take()
        .unwrap()
        .write_all(expected.as_bytes())
        .unwrap();
    let formatted = formatter.wait_with_output().unwrap();
    assert!(formatted.status.success());
    assert_eq!(actual, String::from_utf8(formatted.stdout).unwrap());
}
#[tokio::test]
async fn obsolete_session_http_paths_are_deleted_and_origins_are_checked() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let routes = router(app.clone());
    assert_eq!(
        request(&routes, "GET", "/api/sessions/a/events", Value::Null)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let response = routes
        .oneshot(
            Request::builder()
                .uri("/api/health")
                .header(header::HOST, "localhost")
                .header(header::ORIGIN, "http://foreign.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn browser_resource_paths_fall_back_to_the_embedded_app() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let routes = router(app.clone());
    for path in ["/", "/sessions/session-1", "/projects/project-1"] {
        let response = request(&routes, "GET", path, Value::Null).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
    }
    for path in ["/api", "/api/missing", "/assets/missing.js", "/missing.css"] {
        assert_eq!(
            request(&routes, "GET", path, Value::Null).await.status(),
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn domains_work_without_host_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let routes = router(app.clone());
    for host in [
        "custom.internal:5178",
        "ash.golang.love",
        "127.0.0.1:8080",
        "[::1]:8080",
    ] {
        for origin in [None, Some(format!("https://{host}"))] {
            let mut request = Request::builder()
                .uri("/api/health")
                .header(header::HOST, host);
            if let Some(origin) = origin {
                request = request.header(header::ORIGIN, origin);
            }
            let response = routes
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{host}");
        }
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn same_origin_accepts_https_behind_a_proxy_and_rejects_foreign_requests() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let routes = router(app.clone());
    for (origin, site, status) in [
        ("http://ash.golang.love", "same-origin", StatusCode::OK),
        ("https://ash.golang.love", "same-origin", StatusCode::OK),
        (
            "https://foreign.example",
            "same-origin",
            StatusCode::FORBIDDEN,
        ),
        (
            "https://ash.golang.love:5178",
            "same-origin",
            StatusCode::FORBIDDEN,
        ),
        (
            "https://ash.golang.love",
            "cross-site",
            StatusCode::FORBIDDEN,
        ),
        (
            "wss://ash.golang.love",
            "same-origin",
            StatusCode::FORBIDDEN,
        ),
        ("null", "same-origin", StatusCode::FORBIDDEN),
    ] {
        let response = routes
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .header(header::HOST, "ash.golang.love")
                    .header(header::ORIGIN, origin)
                    .header("sec-fetch-site", site)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{origin}, {site}");
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn websocket_initializes_with_a_same_host_https_origin() {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let routes = router(app.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, routes).await.unwrap();
    });
    let mut request = format!("ws://{address}/rpc").into_client_request().unwrap();
    request
        .headers_mut()
        .insert(header::HOST, "ash.golang.love".parse().unwrap());
    request
        .headers_mut()
        .insert(header::ORIGIN, "https://ash.golang.love".parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version": 12}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "init").await["result"]["protocol_version"],
        12
    );
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}

struct CompactHold {
    started: tokio::sync::Notify,
}
impl ModelClient for CompactHold {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        if request
            .system
            .as_deref()
            .is_some_and(|s| s.starts_with("Create a concise handoff"))
        {
            self.started.notify_one();
            Ok(Box::pin(futures::stream::pending()))
        } else {
            TestModel.stream(request)
        }
    }
}
#[tokio::test]
async fn stop_is_processed_while_a_compact_rpc_is_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(CompactHold {
        started: tokio::sync::Notify::new(),
    });
    let app = embedded_model(dir.path(), model.clone()).await;
    let id = ash_core::SessionId::new();
    app.create_session(id, app.projects().await.unwrap()[0].id, None, None)
        .await
        .unwrap();
    app.followup(
        app.session(id).await.unwrap().session.selected_branch_id,
        ash_core::MessageId::new(),
        "input".into(),
        None,
    )
    .await
    .unwrap();
    app.drain(id).await.unwrap();
    let revision = app.session(id).await.unwrap().session.revision;
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({ "protocol_version":12}),
    )
    .await;
    response(&mut socket, "init").await;
    send_rpc(
        &mut socket,
        "compact",
        "session/compact",
        object!({ "session_id":id,"expected_revision":revision.to_string()}),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(5), model.started.notified())
        .await
        .unwrap();
    let live = app.read_session(id).await.unwrap();
    let live_part = live.messages.last().unwrap().parts.last().unwrap();
    assert!(matches!(
        live_part.body,
        ash_app::PartContent::Summary {
            progress: ash_core::SummaryProgress::Running { .. },
            ..
        }
    ));
    send_rpc(
        &mut socket,
        "stop",
        "session/stop",
        object!({ "root_id":id}),
    )
    .await;
    let mut responses = std::collections::HashMap::new();
    while responses.len() < 2 {
        let value = next_json(&mut socket).await;
        responses.insert(value["id"].as_str().unwrap().to_owned(), value);
    }
    assert_eq!(responses["stop"]["result"], Value::Null);
    assert!(responses["compact"].get("error").is_some());
    assert_eq!(
        app.session(id).await.unwrap().last_result,
        Some(ash_core::MessageResult::Cancelled)
    );
    let finished = app.read_session(id).await.unwrap();
    let part = finished.messages.last().unwrap().parts.last().unwrap();
    assert_eq!(part.id, live_part.id);
    assert!(matches!(
        part.body,
        ash_app::PartContent::Summary {
            progress: ash_core::SummaryProgress::Cancelled { .. },
            ..
        }
    ));
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}
struct BarrierTerminalModel {
    compact: CompactHold,
    first: std::sync::atomic::AtomicBool,
    release: Arc<tokio::sync::Notify>,
}
impl ModelClient for BarrierTerminalModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        if request
            .system
            .as_deref()
            .is_some_and(|s| s.starts_with("Create a concise handoff"))
            || self.first.swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return self.compact.stream(request);
        }
        let release = self.release.clone();
        Ok(Box::pin(
            futures::stream::once(async move {
                release.notified().await;
                // JSON escaping makes the public message exceed its 8 MiB budget.
                Ok(ModelEvent::Text("\"".repeat(5 * 1024 * 1024)))
            })
            .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                StopReason::EndTurn,
            ))])),
        ))
    }
}
#[tokio::test]
async fn terminal_notification_interrupts_a_pending_batch_response_barrier() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(BarrierTerminalModel {
        compact: CompactHold {
            started: tokio::sync::Notify::new(),
        },
        first: std::sync::atomic::AtomicBool::new(true),
        release: Arc::new(tokio::sync::Notify::new()),
    });
    let app = embedded_model(dir.path(), model.clone()).await;
    let project = app.projects().await.unwrap()[0].id;
    let affected = ash_core::SessionId::new();
    let compacting = ash_core::SessionId::new();
    for session in [affected, compacting] {
        app.create_session(session, project, None, None)
            .await
            .unwrap();
    }
    app.followup(
        app.session(compacting)
            .await
            .unwrap()
            .session
            .selected_branch_id,
        ash_core::MessageId::new(),
        "compact this".into(),
        None,
    )
    .await
    .unwrap();
    app.drain(compacting).await.unwrap();
    let revision = app.session(compacting).await.unwrap().session.revision;
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version":12}),
    )
    .await;
    response(&mut socket, "init").await;
    send_rpc(
        &mut socket,
        "affected",
        "subscription/subscribe",
        object!({"scope":{"kind":"session","session_id":affected}}),
    )
    .await;
    let reply = response(&mut socket, "affected").await;
    subscription_snapshot(&mut socket, &reply["result"]["subscription_id"]).await;
    app.followup(
        app.session(affected)
            .await
            .unwrap()
            .session
            .selected_branch_id,
        ash_core::MessageId::new(),
        "oversized answer".into(),
        None,
    )
    .await
    .unwrap();
    socket
        .send(tokio_tungstenite::tungstenite::Message::Text(
            object!([
                {"jsonrpc":"2.0","id":"subscribe","method":"subscription/subscribe",
                 "params":{"scope":{"kind":"session","session_id":compacting}}},
                {"jsonrpc":"2.0","id":"compact","method":"session/compact",
                 "params":{"session_id":compacting,"expected_revision":revision.to_string()}}
            ])
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), model.compact.started.notified())
        .await
        .unwrap();
    let execution = app
        .session(affected)
        .await
        .unwrap()
        .active_message_id
        .unwrap();
    model.release.notify_one();
    let terminal = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let packet = next_json(&mut socket).await;
            if packet["method"] == "observation/closed" {
                break packet;
            }
        }
    })
    .await;
    // Clean up the intentionally pending compact even when the terminal regresses.
    app.stop(compacting).await.unwrap();
    let terminal = terminal.expect("terminal notification was blocked by the batch response");
    assert_eq!(terminal["params"]["kind"], "MessageTooLarge");
    assert_eq!(terminal["params"]["message_id"], execution.to_string());
    assert_eq!(
        terminal["params"]["message"],
        ash_core::AppError::MessageTooLarge {
            message_id: execution
        }
        .to_string()
    );
    let close = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(
        close,
        tokio_tungstenite::tungstenite::Message::Close(_)
    ));
    server.abort();
    app.shutdown().await.unwrap();
}
struct WritingModel;
impl ModelClient for WritingModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let wrote = request
            .context
            .current()
            .unwrap()
            .1
            .iter()
            .any(|item| item.tool_call().is_some());
        let event = if wrote {
            ModelEvent::Text("file written".into())
        } else {
            ModelEvent::ToolCall {
                id: ash_core::ToolCallId::new(),
                name: "write".into(),
                arguments: object!({"path":"result.txt","content":"recorded line\n"}).to_string(),
            }
        };
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn tool_details_load_over_rpc_without_exposing_the_initial_context_baseline() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("AGENTS.md"), "Local instructions").unwrap();
    let app = embedded_model(dir.path(), Arc::new(WritingModel)).await;
    let id = ash_core::SessionId::new();
    app.create_session(id, app.projects().await.unwrap()[0].id, None, None)
        .await
        .unwrap();
    app.followup(
        app.session(id).await.unwrap().session.selected_branch_id,
        ash_core::MessageId::new(),
        "write".into(),
        None,
    )
    .await
    .unwrap();
    app.drain(id).await.unwrap();
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version":12}),
    )
    .await;
    assert!(response(&mut socket, "init").await.get("error").is_none());
    send_rpc(
        &mut socket,
        "sub",
        "subscription/subscribe",
        object!({"scope":{"kind":"session","session_id":id}}),
    )
    .await;
    let reply = response(&mut socket, "sub").await;
    let snapshot = subscription_snapshot(&mut socket, &reply["result"]["subscription_id"]).await;
    let output = snapshot["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "assistant")
        .unwrap();
    assert!(output["parts"]
        .as_array()
        .unwrap()
        .iter()
        .all(
            |part| part["body"]["kind"] != "context" && part["body"]["kind"] != "context_baseline"
        ));
    let stored = app
        .message(output["id"].as_str().unwrap().parse().unwrap())
        .await
        .unwrap();
    assert!(stored.parts.iter().any(|part| matches!(&part.body,
        ash_core::PartBody::ContextBaseline { values, .. } if values.iter().any(|value| matches!(&value.update,
            ash_core::ContextUpdate::Instructions { files } if files.iter().any(|file| file.body == "Local instructions")
        ))
    )));
    assert_eq!(output["overview"]["tool_count"], 1);
    send_rpc(
        &mut socket,
        "process",
        "session/process",
        object!({
            "subscription_id": reply["result"]["subscription_id"], "request_id":"process-page",
            "session_id":id, "message_id":output["id"], "position":{"kind":"latest"}
        }),
    )
    .await;
    let page = loop {
        let packet = next_json(&mut socket).await;
        if packet["method"] == "page" && packet["params"]["request_id"] == "process-page" {
            break packet["params"]["page"].clone();
        }
    };
    assert_eq!(page["kind"], "process");
    assert!(page["parts"]
        .as_array()
        .unwrap()
        .iter()
        .all(|part| part["body"]["kind"] != "context_baseline"));
    let tool = page["parts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|part| part["body"]["kind"] == "tool")
        .unwrap();
    let progress = &tool["body"]["progress"];
    assert!(progress.get("input").is_none());
    assert!(progress.get("input_text").is_none());
    assert_eq!(progress["preview"]["resource"]["kind"], "file");
    assert_eq!(progress["preview"]["resource"]["path"], "result.txt");
    for method in ["session/toolInput", "session/toolResult"] {
        send_rpc(
            &mut socket,
            "detail",
            method,
            object!({"session_id":id,"message_id":output["id"],"part_id":tool["id"]}),
        )
        .await;
        let detail = response(&mut socket, "detail").await;
        assert_eq!(detail["result"]["kind"], "available");
        assert_eq!(detail["result"]["durability"], "confirmed");
        if method == "session/toolInput" {
            assert_eq!(
                detail["result"]["content"],
                object!({"path":"result.txt","content":"recorded line\n"})
            );
        } else {
            assert!(detail["result"]["content"]["text"]
                .as_str()
                .unwrap()
                .contains("result.txt"));
        }
        send_rpc(&mut socket,"foreign-detail",method,object!({"session_id":ash_core::SessionId::new(),"message_id":output["id"],"part_id":tool["id"]})).await;
        assert_eq!(
            response(&mut socket, "foreign-detail").await["error"]["data"]["kind"],
            "Forbidden"
        );
    }
    send_rpc(
        &mut socket,
        "patch",
        "session/fileChange",
        object!({"session_id":id,"message_id":output["id"],"position":0}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "patch").await["error"]["code"],
        -32601
    );
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}

struct LargeModel;
impl ModelClient for LargeModel {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        Ok(Box::pin(futures::stream::iter(vec![
            Ok(ModelEvent::Text("界".repeat(30000))),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}
#[tokio::test]
async fn full_snapshot_includes_large_utf8_bodies_without_content_fetches() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded_model(dir.path(), Arc::new(LargeModel)).await;
    let id = ash_core::SessionId::new();
    app.create_session(id, app.projects().await.unwrap()[0].id, None, None)
        .await
        .unwrap();
    for _ in 0..4 {
        app.followup(
            app.session(id).await.unwrap().session.selected_branch_id,
            ash_core::MessageId::new(),
            "input".into(),
            None,
        )
        .await
        .unwrap();
        app.drain(id).await.unwrap();
    }
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version":12}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "init").await["result"]["protocol_version"],
        12
    );
    send_rpc(
        &mut socket,
        "sub",
        "subscription/subscribe",
        object!({"scope":{"kind":"session","session_id":id}}),
    )
    .await;
    let reply = response(&mut socket, "sub").await;
    let snapshot = subscription_snapshot(&mut socket, &reply["result"]["subscription_id"]).await;
    assert!(serde_json::to_vec(&snapshot).unwrap().len() > 256 * 1024);
    assert!(snapshot.get("next_cursor").is_none());
    let outputs = snapshot["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["role"] == "assistant")
        .collect::<Vec<_>>();
    assert_eq!(outputs.len(), 4);
    assert!(outputs.iter().all(|e| e["parts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|part| part["body"]["kind"] == "text" && part["body"]["text"] == "界".repeat(30000))
        && e.get("content_ref").is_none()));
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn saved_models_route_the_next_turn_through_the_new_connection_without_a_restart() {
    let received = Arc::new(std::sync::Mutex::new(None));
    let capture = received.clone();
    let provider = axum::Router::new().route("/v1/chat/completions", axum::routing::post(move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<serde_json::Value>| {
        let capture = capture.clone();
        async move {
            *capture.lock().unwrap() = Some((headers.get("authorization").unwrap().to_str().unwrap().to_owned(), body));
            ([("content-type", "text/event-stream")], "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hot reload response\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, provider).await.unwrap();
    });
    let directory = tempfile::tempdir().unwrap();
    let app = settings_app(directory.path()).await;
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let session = ash_core::SessionId::new();
    app.create_session(session, project.id, None, None)
        .await
        .unwrap();
    let routes = router(app.clone());
    let config = serde_json::json!({"providers":{"test":{"base_url":base_url,"api_key":"updated-fixture-key","models":{"renamed-model":{"protocol":"openai","context_window":16000}}}}});
    assert_eq!(
        request(&routes, "PUT", "/api/settings/models", config)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    app.followup(
        app.session(session)
            .await
            .unwrap()
            .session
            .selected_branch_id,
        ash_core::MessageId::new(),
        "check the new connection".into(),
        None,
    )
    .await
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.drain(session))
        .await
        .unwrap()
        .unwrap();
    let (authorization, body) = received
        .lock()
        .unwrap()
        .clone()
        .expect("the reloaded provider was not called");
    assert_eq!(authorization, "Bearer updated-fixture-key");
    assert_eq!(body["model"], "renamed-model");
    assert_eq!(
        app.session(session)
            .await
            .unwrap()
            .session
            .config
            .model
            .as_str(),
        "test/renamed-model"
    );
    app.shutdown().await.unwrap();
    server.abort();
}

#[test]
fn consumed_delivery_preserves_its_required_part_reference() {
    let receipt = ash_core::Delivery::Consumed {
        by: ash_core::PartRef {
            session_id: "00000000-0000-0000-0000-000000000001".parse().unwrap(),
            message_id: "00000000-0000-0000-0000-000000000002".parse().unwrap(),
            part_id: "00000000-0000-0000-0000-000000000003".parse().unwrap(),
        },
    };
    let public = crate::dto::Delivery::from(&receipt);
    let crate::dto::Delivery::Consumed { by } = &public else {
        panic!("consumed receipt must remain consumed");
    };
    let _: &String = &by.part_id;
    insta::assert_json_snapshot!(public, @r#"
    {
      "kind": "consumed",
      "by": {
        "session_id": "00000000-0000-0000-0000-000000000001",
        "message_id": "00000000-0000-0000-0000-000000000002",
        "part_id": "00000000-0000-0000-0000-000000000003"
      }
    }
    "#);
}

#[test]
fn public_message_parts_preserve_images_and_never_expose_provider_continuation() {
    use ash_core::{
        Branch, BranchId, Message, MessageId, Part, PartBody, ProviderData, QueueOrder, SessionId,
    };
    let session = SessionId::new();
    let branch_id = BranchId::new();
    let mut branch = Branch::root(branch_id, session);
    let mut input = Message::input(
        MessageId::new(),
        session,
        branch_id,
        "image input".into(),
        QueueOrder(1),
        String::new(),
    );
    let mut message = branch
        .claim(&mut input, MessageId::new(), String::new())
        .unwrap();
    let mut thought = Part::new(PartBody::Reasoning {
        text: "visible thought".into(),
        elapsed_seconds: 1,
    });
    thought.provider = Some(ProviderData {
        tools_hash: None,
        route: "p/m".into(),
        protocol: "anthropic".into(),
        model: "m".into(),
        data: serde_json::json!({"signature":"provider-private-secret"}),
    });
    message
        .confirm(
            vec![
                thought,
                Part::new(PartBody::Image {
                    media_type: "image/png".into(),
                    data: vec![1, 2, 3].into(),
                    alt: Some("image".into()),
                }),
            ],
            Default::default(),
        )
        .unwrap();
    let public = serde_json::to_value(crate::dto::Message::from(&ash_app::MessageView::new(
        &message,
    )))
    .unwrap();
    assert!(public["parts"].as_array().unwrap().is_empty());
    assert_eq!(public["overview"]["process_count"], 2);
    let page = ash_app::ReadPage::Process {
        page: ash_app::ProcessPage {
            range: ash_app::ProcessRange {
                range_id: "page".into(),
                session_id: session,
                message_id: message.id,
                start: 0,
                end: 2,
                before: None,
                after: None,
            },
            parts: message
                .parts
                .iter()
                .enumerate()
                .filter_map(|(position, part)| {
                    ash_app::PartView::new(
                        part,
                        ash_app::PartDurability::Confirmed,
                        position as u64,
                    )
                })
                .collect(),
        },
    };
    let public = serde_json::to_value(crate::dto::ReadPage::from(&page)).unwrap();
    assert_eq!(public["parts"][0]["body"]["text"], "visible thought");
    assert!(public["parts"][1]["body"].get("data").is_none());
    assert!(public["parts"][1]["body"]["url"]
        .as_str()
        .unwrap()
        .starts_with("/api/session/attachment?"));
    assert_eq!(public["parts"][1]["body"]["alt"], "image");
    assert!(public["parts"][0].get("provider").is_none());
    assert!(!public.to_string().contains("provider-private-secret"));
}

#[tokio::test]
async fn bot_detail_returns_current_config_and_rejects_non_bots_and_deleted_sessions() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path()).await;
    let project = app.projects().await.unwrap()[0].id;
    let id = ash_core::SessionId::new();
    let created = app
        .create_bot(ash_app::CreateBot {
            id,
            project_id: project,
            config: ash_app::BotConfiguration {
                name: "Detail Bot".into(),
                profile: ash_agent::Profile::builtin("bot").unwrap(),
                model: None,
                enabled: false,
            },
        })
        .await
        .unwrap();
    let routes = router(app.clone());
    let uri = format!("/api/bots/{id}");
    let detail = json(request(&routes, "GET", &uri, serde_json::Value::Null).await).await;
    assert_eq!(detail, serde_json::to_value(&created).unwrap());

    // The returned Profile must be the owned config, not today's built-in template.
    let profile = ash_agent::Profile::parse(
        "bot",
        "---\ndescription: Updated Bot\n---\nUpdated Bot instructions",
    )
    .unwrap();
    let updated = app
        .update_bot(
            id,
            ash_app::BotConfiguration {
                name: "Updated Bot".into(),
                profile,
                model: None,
                enabled: false,
            },
            created.session.session.revision,
        )
        .await
        .unwrap();
    let detail = json(request(&routes, "GET", &uri, serde_json::Value::Null).await).await;
    let expected = serde_json::to_value(&updated).unwrap();
    assert_eq!(detail["session"]["config"], expected["session"]["config"]);
    assert_eq!(
        detail["session"]["revision"],
        expected["session"]["revision"]
    );
    assert_eq!(detail["session"]["title"], "Updated Bot");
    assert_eq!(detail["enabled"], false);

    let ordinary = ash_core::SessionId::new();
    app.create_session(ordinary, project, None, None)
        .await
        .unwrap();
    for missing in [ordinary, ash_core::SessionId::new()] {
        assert_eq!(
            request(
                &routes,
                "GET",
                &format!("/api/bots/{missing}"),
                serde_json::Value::Null,
            )
            .await
            .status(),
            StatusCode::NOT_FOUND
        );
    }
    app.delete_session(id, updated.session.session.revision)
        .await
        .unwrap();
    assert_eq!(
        request(&routes, "GET", &uri, serde_json::Value::Null)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_delete_rejects_non_bots_without_deleting_the_session() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path()).await;
    let project = app.projects().await.unwrap()[0].id;
    let ordinary = ash_core::SessionId::new();
    app.create_session(ordinary, project, None, None)
        .await
        .unwrap();
    let before = app.session(ordinary).await.unwrap();
    let routes = router(app.clone());
    assert_eq!(
        request(
            &routes,
            "DELETE",
            &format!(
                "/api/bots/{ordinary}?expected_revision={}",
                before.session.revision
            ),
            serde_json::Value::Null,
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    let after = app.session(ordinary).await.unwrap();
    assert_eq!(
        serde_json::to_value(&after).unwrap(),
        serde_json::to_value(&before).unwrap()
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_delete_requires_the_current_revision_and_rejects_missing_bots() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path()).await;
    let project = app.projects().await.unwrap()[0].id;
    let id = ash_core::SessionId::new();
    let created = app
        .create_bot(ash_app::CreateBot {
            id,
            project_id: project,
            config: ash_app::BotConfiguration {
                name: "Delete Bot".into(),
                profile: ash_agent::Profile::builtin("bot").unwrap(),
                model: None,
                enabled: false,
            },
        })
        .await
        .unwrap();
    let revision = created.session.session.revision;
    let routes = router(app.clone());
    assert_eq!(
        request(
            &routes,
            "DELETE",
            &format!("/api/bots/{id}?expected_revision={}", revision + 1),
            serde_json::Value::Null,
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        app.bot(id).await.unwrap().session.session.revision,
        revision
    );
    let uri = format!("/api/bots/{id}?expected_revision={revision}");
    assert_eq!(
        request(&routes, "DELETE", &uri, serde_json::Value::Null)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert!(matches!(
        app.session(id).await,
        Err(ash_core::AshError::App(ash_core::AppError::NotFound))
    ));
    for missing in [id, ash_core::SessionId::new()] {
        assert_eq!(
            request(
                &routes,
                "DELETE",
                &format!("/api/bots/{missing}?expected_revision={revision}"),
                serde_json::Value::Null,
            )
            .await
            .status(),
            StatusCode::NOT_FOUND
        );
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn channel_rest_and_feishu_webhook_enforce_local_origin_and_token_boundaries() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path()).await;
    let project = app.projects().await.unwrap()[0].id;
    let bot = ash_core::SessionId::new();
    app.create_bot(ash_app::CreateBot {
        id: bot,
        project_id: project,
        config: ash_app::BotConfiguration {
            name: "Boundary Bot".into(),
            profile: ash_agent::Profile::builtin("bot").unwrap(),
            model: None,
            enabled: false,
        },
    })
    .await
    .unwrap();
    let local_bot = ash_core::SessionId::new();
    app.create_bot(ash_app::CreateBot {
        id: local_bot,
        project_id: project,
        config: ash_app::BotConfiguration {
            name: "Local Bot".into(),
            profile: ash_agent::Profile::builtin("bot").unwrap(),
            model: None,
            enabled: false,
        },
    })
    .await
    .unwrap();
    app.save_channel(ash_app::ChannelConfiguration {
        id: "local".into(),
        name: "Local".into(),
        bot_id: local_bot,
        transport: ash_app::ChannelTransport::Local,
        conversation: "local".into(),
        allowed_senders: vec!["local-user".into()],
        enabled: true,
    })
    .await
    .unwrap();
    let token_env = format!("ASH_WEB_TEST_FEISHU_TOKEN_{}", ash_core::SessionId::new());
    std::env::set_var(&token_env, "verify-token");
    app.save_channel(ash_app::ChannelConfiguration {
        id: "feishu".into(),
        name: "Feishu".into(),
        bot_id: bot,
        transport: ash_app::ChannelTransport::Feishu {
            app_id: "app-id".into(),
            app_secret_env: "ASH_WEB_TEST_FEISHU_SECRET_UNUSED".into(),
            verification_token_env: token_env.clone(),
            bot_open_id: "ou_bot".into(),
        },
        conversation: "oc_1".into(),
        allowed_senders: vec!["ou_sender".into()],
        enabled: true,
    })
    .await
    .unwrap();
    let routes = router(app.clone());
    let bots = json(request(&routes, "GET", "/api/bots", serde_json::Value::Null).await).await;
    assert_eq!(bots["bots"].as_array().unwrap().len(), 2);
    assert!(bots["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|profile| profile["name"] == "bot"));
    assert!(bots["bots"][0]["session"]["revision"].is_number());
    let resources = json(
        request(
            &routes,
            "GET",
            &format!("/api/bots/resources?project_id={project}"),
            serde_json::Value::Null,
        )
        .await,
    )
    .await;
    assert!(resources["tools"].is_array());
    assert!(resources["skills"].is_array());

    let local = serde_json::json!({
        "external_id": "local-1",
        "conversation": "local",
        "sender": "local-user",
        "input": { "content": [{ "Text": "local hello" }] }
    });
    let first =
        json(request(&routes, "POST", "/api/channels/local/input", local.clone()).await).await;
    assert_eq!(first["fresh"], true);
    let duplicate = json(request(&routes, "POST", "/api/channels/local/input", local).await).await;
    assert_eq!(duplicate["fresh"], false);
    assert_eq!(duplicate["message_id"], first["message_id"]);
    assert_eq!(
        request(
            &routes,
            "POST",
            "/api/channels/feishu/input",
            serde_json::json!({
                "external_id": "local-2",
                "conversation": "oc_1",
                "sender": "ou_sender",
                "input": { "content": [{ "Text": "wrong boundary" }] }
            }),
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );

    let challenge = serde_json::json!({
        "type": "url_verification",
        "challenge": "challenge-value",
        "token": "verify-token"
    });
    let accepted = json(request(&routes, "POST", "/channels/feishu/feishu", challenge).await).await;
    assert_eq!(accepted["challenge"], "challenge-value");
    assert_eq!(
        request(
            &routes,
            "POST",
            "/channels/feishu/feishu",
            serde_json::json!({
                "type": "url_verification",
                "challenge": "challenge-value",
                "token": "wrong"
            }),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &routes,
            "POST",
            "/channels/feishu/feishu",
            serde_json::json!({ "encrypt": "ciphertext" }),
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );

    let event = |sender_type: &str, mention: bool, message_id: &str| {
        let mentions = if mention {
            serde_json::json!([
                { "key": "@_user_1", "id": { "open_id": "ou_bot" }, "name": "Bot" }
            ])
        } else {
            serde_json::json!([
                { "key": "@_user_1", "id": { "open_id": "ou_other" }, "name": "Other" }
            ])
        };
        serde_json::json!({
            "header": {
                "event_type": "im.message.receive_v1",
                "token": "verify-token"
            },
            "event": {
                "sender": {
                    "sender_type": sender_type,
                    "sender_id": { "open_id": "ou_sender" }
                },
                "message": {
                    "message_id": message_id,
                    "chat_id": "oc_1",
                    "chat_type": "group",
                    "message_type": "text",
                    "content": serde_json::json!({ "text": "@_user_1 hello" }).to_string(),
                    "mentions": mentions
                }
            }
        })
    };
    assert_eq!(
        request(
            &routes,
            "POST",
            "/channels/feishu/feishu",
            event("user", false, "om_ignored"),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(app.session(bot).await.unwrap().queued, 0);
    assert_eq!(
        request(
            &routes,
            "POST",
            "/channels/feishu/feishu",
            event("app", true, "om_bot"),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(app.session(bot).await.unwrap().queued, 0);
    assert_eq!(
        request(
            &routes,
            "POST",
            "/channels/feishu/feishu",
            event("user", true, "om_accepted"),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(app.session(bot).await.unwrap().queued, 1);
    assert_eq!(
        request(
            &routes,
            "POST",
            "/channels/feishu/feishu",
            event("user", true, "om_accepted"),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(app.session(bot).await.unwrap().queued, 1);

    std::env::set_var(&token_env, "   ");
    assert_eq!(
        request(
            &routes,
            "POST",
            "/channels/feishu/feishu",
            serde_json::json!({
                "header": { "event_type": "im.message.receive_v1" },
                "event": {}
            }),
        )
        .await
        .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}
