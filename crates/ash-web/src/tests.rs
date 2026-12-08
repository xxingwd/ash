mod bot_accounts;
mod bot_schedules;
mod goals;
mod model_discovery;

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
async fn rpc_page(socket: &mut Socket, method: &str, params: Value) -> Value {
    let id = "read-page";
    send_rpc(socket, id, method, params).await;
    let reply = response(socket, id).await;
    assert!(reply.get("error").is_none(), "{reply}");
    reply["result"].clone()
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
        object!({"protocol_version":22}),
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
async fn project_order_invalidates_navigation_and_model_preferences_remain_private() {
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
            object!({"protocol_version":22}),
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
    assert_eq!(response(&mut observer, "sub").await["result"], Value::Null);
    let projects = rpc_page(&mut observer, "project/list", object!({})).await;
    assert_eq!(projects[0]["id"], first.to_string());
    assert_eq!(projects[1]["id"], second.to_string());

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
    let event = next_json(&mut observer).await;
    assert_eq!(event["params"]["event"]["kind"], "projects_changed");
    send_rpc(&mut observer, "list", "project/list", object!({})).await;
    let listed = response(&mut observer, "list").await;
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

    let listed = rpc_page(&mut observer, "project/list", object!({})).await;
    assert_eq!(listed[0]["id"], second.to_string());
    writer.close(None).await.unwrap();
    observer.close(None).await.unwrap();
    writer_server.abort();
    observer_server.abort();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn websocket_subscription_is_scope_based_and_send_returns_only_null() {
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
        object!({ "protocol_version":22}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "init").await["result"]["protocol_version"],
        22
    );
    send_rpc(
        &mut socket,
        "sub",
        "subscription/subscribe",
        object!({ "scope":{ "kind":"session","session_id":id} }),
    )
    .await;
    let reply = response(&mut socket, "sub").await;
    assert_eq!(reply["result"], Value::Null);
    let header = rpc_page(&mut socket, "session/read", object!({"session_id":id})).await;
    assert_eq!(header["revision"], "0");
    let input = ash_core::ItemId::new();
    let params = object!({ "mode":"followup", "branch_id":app.session(id).await.unwrap().session.selected_branch_id,"input_item_id":input,"input":{ "content":[{ "kind":"text","text":"hello"} ]} });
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
    assert_eq!(reply["error"]["data"]["kind"], "Conflict");
    let branch = app.session(id).await.unwrap().session.selected_branch_id;
    send_rpc(
        &mut socket,
        "history",
        "session/history",
        object!({
            "session_id":id,"branch_id":branch,"position":{"kind":"latest"}
        }),
    )
    .await;
    assert_eq!(
        response(&mut socket, "history").await["result"]["turns"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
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
        object!({"protocol_version":22}),
    )
    .await;
    response(&mut socket, "init").await;
    let input = ash_core::ItemId::new();
    let mut params = object!({"branch_id":branch,"input_item_id":input,"input":{"content":[{"kind":"text","text":"background"}]}});
    send_rpc(&mut socket, "missing", "session/send", params.clone()).await;
    assert_eq!(
        response(&mut socket, "missing").await["error"]["code"],
        -32602
    );
    params["mode"] = object!("inject");
    send_rpc(&mut socket, "inject", "session/send", params.clone()).await;
    assert_eq!(response(&mut socket, "inject").await["result"], Value::Null);
    assert!(app.session(session).await.unwrap().active_turn_id.is_none());
    params["mode"] = object!("followup");
    send_rpc(&mut socket, "conflict", "session/send", params).await;
    assert_eq!(
        response(&mut socket, "conflict").await["error"]["data"]["kind"],
        "Conflict"
    );
    send_rpc(
        &mut socket,
        "sub",
        "subscription/subscribe",
        object!({"scope":{"kind":"session","session_id":session}}),
    )
    .await;
    assert_eq!(response(&mut socket, "sub").await["result"], Value::Null);
    let snapshot = rpc_page(&mut socket, "session/read", object!({"session_id":session})).await;
    assert!(snapshot.get("items").is_none());
    send_rpc(
        &mut socket,
        "queue",
        "session/queue",
        object!({"session_id":session,"branch_id":branch}),
    )
    .await;
    let queue = response(&mut socket, "queue").await;
    let queued = queue["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == input.to_string())
        .unwrap();
    assert_eq!(queued["body"]["submission"]["original_mode"], "inject");
    assert_eq!(queued["body"]["content"][0]["text"], "background");
    let turn_id = queued["turn_id"].clone();
    send_rpc(&mut socket, "overviews", "session/itemOverviews", object!({"observed_session_id":session,"session_id":session,"branch_id":branch,"turn_id":turn_id,"item_ids":[input,input,ash_core::ItemId::new()]})).await;
    let result = response(&mut socket, "overviews").await;
    let items = result["result"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], input.to_string());
    assert_eq!(items[0]["body"]["content"][0]["text"], "background");

    let other = ash_core::SessionId::new();
    app.create_session(other, project, None, None)
        .await
        .unwrap();
    let other_branch = app.session(other).await.unwrap().session.selected_branch_id;
    send_rpc(&mut socket,"foreign","session/itemDetail",object!({"observed_session_id":session,"session_id":other,"branch_id":other_branch,"item_id":input})).await;
    assert_eq!(
        response(&mut socket, "foreign").await["error"]["data"]["kind"],
        "Forbidden"
    );
    send_rpc(&mut socket,"stale","session/itemDetail",object!({"observed_session_id":session,"session_id":session,"branch_id":other_branch,"item_id":input})).await;
    assert_eq!(
        response(&mut socket, "stale").await["error"]["data"]["kind"],
        "Conflict"
    );
    send_rpc(
        &mut socket,
        "retired",
        "session/inputs",
        object!({"session_id":session,"input_ids":[input]}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "retired").await["error"]["code"],
        -32601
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
        object!({"protocol_version":22}),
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
async fn archive_batch_rpc_rejects_stale_targets_and_publishes_one_project_event() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let project = app.projects().await.unwrap()[0].id;
    let [above, first, second] = [
        "00000000-0000-4000-8000-000000000001",
        "00000000-0000-4000-8000-000000000002",
        "00000000-0000-4000-8000-000000000003",
    ]
    .map(|id| id.parse::<ash_core::SessionId>().unwrap());
    for session in [above, first, second] {
        app.create_session(session, project, None, None)
            .await
            .unwrap();
    }
    app.rename_session(second, "Retained title".into(), 0)
        .await
        .unwrap();
    let before = app.session(second).await.unwrap().session;
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version":22}),
    )
    .await;
    assert!(response(&mut socket, "init").await.get("error").is_none());

    let mut subscriptions = Vec::new();
    for scope in [
        object!({"kind":"session","session_id":first}),
        object!({"kind":"project","project_id":project}),
    ] {
        send_rpc(
            &mut socket,
            "sub",
            "subscription/subscribe",
            object!({"scope":scope.clone()}),
        )
        .await;
        assert_eq!(response(&mut socket, "sub").await["result"], Value::Null);
        subscriptions.push(scope);
    }
    let params = |rev| {
        object!({"project_id":project,"sessions":[
            {"session_id":first,"expected_revision":"0"},
            {"session_id":second,"expected_revision":rev},
        ]})
    };
    send_rpc(&mut socket, "stale", "session/archiveBatch", params("0")).await;
    let rejected = next_json(&mut socket).await;
    assert_eq!(rejected["id"], "stale");
    assert_eq!(rejected["error"]["data"]["kind"], "Conflict");
    assert_eq!(app.session(first).await.unwrap().session.revision, 0);

    send_rpc(&mut socket, "batch", "session/archiveBatch", params("1")).await;
    let mut events = Vec::new();
    let mut acknowledged = false;
    for _ in 0..3 {
        let packet = next_json(&mut socket).await;
        if packet["id"] == "batch" {
            assert_eq!(packet.get("result"), Some(&Value::Null));
            acknowledged = true;
        } else {
            assert_eq!(packet["method"], "event");
            assert_eq!(packet["jsonrpc"], "2.0");
            events.push(packet);
        }
    }
    assert!(acknowledged);
    assert_eq!(
        events
            .iter()
            .map(|packet| &packet["params"]["scope"])
            .collect::<Vec<_>>(),
        [&subscriptions[1], &subscriptions[0]]
    );
    for packet in &events {
        assert_eq!(
            packet["params"]["event"],
            object!({"kind":"sessions_changed","project_id":project})
        );
    }
    assert!(!app.session(above).await.unwrap().session.archived);
    assert!(app.session(first).await.unwrap().session.archived);
    assert_eq!(
        app.session(second).await.unwrap().session,
        ash_app::Session {
            archived: true,
            revision: 2,
            ..before
        }
    );
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn history_limits_apply_only_to_direct_branch_pages_over_rpc() {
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
        app.followup(branch, ash_core::ItemId::new(), "hello".into(), None)
            .await
            .unwrap();
        app.drain(session).await.unwrap();
    }
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version":22}),
    )
    .await;
    response(&mut socket, "init").await;
    send_rpc(
        &mut socket,
        "retired_limit",
        "subscription/subscribe",
        object!({"scope":{"kind":"session","session_id":session},"history_limit":5}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "retired_limit").await["error"]["code"],
        -32602
    );
    send_rpc(
        &mut socket,
        "sub",
        "subscription/subscribe",
        object!({"scope":{"kind":"session","session_id":session}}),
    )
    .await;
    assert_eq!(response(&mut socket, "sub").await["result"], Value::Null);
    let snapshot = rpc_page(&mut socket, "session/read", object!({"session_id":session})).await;
    assert!(snapshot.get("history").is_none());
    assert!(snapshot.get("turns").is_none());
    assert!(snapshot.get("items").is_none());
    for limit in [0, 21] {
        send_rpc(
            &mut socket,
            "invalid",
            "session/history",
            object!({
                "session_id":session, "branch_id":branch,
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
        "latest",
        "session/history",
        object!({
            "session_id":session,"branch_id":branch,"position":{"kind":"latest"},"limit":5
        }),
    )
    .await;
    let latest = response(&mut socket, "latest").await["result"].clone();
    assert_eq!(latest["range"]["turn_ids"].as_array().unwrap().len(), 5);
    send_rpc(
        &mut socket,
        "read",
        "session/history",
        object!({
            "session_id":session,"branch_id":branch,
            "position":{"kind":"before","turn_id":latest["range"]["before"]},"limit":2
        }),
    )
    .await;
    let page = response(&mut socket, "read").await["result"].clone();
    assert_eq!(page["turns"].as_array().unwrap().len(), 1);
    assert!(page["range"].get("range_id").is_none());
    assert_eq!(
        latest["turns"][0]["state"]["parent"]["turn_id"],
        page["turns"][0]["id"]
    );

    let head = serde_json::from_value(latest["range"]["visible_cursor"].clone()).unwrap();
    let revision = app.session(session).await.unwrap().session.revision;
    let fork = ash_core::BranchId::new();
    let change = app.fork(session, fork, Some(head), revision).await.unwrap();
    assert_eq!(change.session.session.selected_branch_id, fork);
    let replacement = rpc_page(&mut socket, "session/read", object!({"session_id":session})).await;
    assert_eq!(replacement["selected_branch_id"], fork.to_string());
    assert!(replacement.get("history").is_none());
    send_rpc(
        &mut socket,
        "fork",
        "session/history",
        object!({
            "session_id":session,"branch_id":fork,"position":{"kind":"latest"},"limit":5
        }),
    )
    .await;
    let fork_page = response(&mut socket, "fork").await["result"].clone();
    assert_eq!(fork_page["range"]["branch_id"], fork.to_string());
    assert_eq!(fork_page["range"]["turn_ids"], latest["range"]["turn_ids"]);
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
        object!({ "protocol_version":22}),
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
        object!({"protocol_version": 22}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "init").await["result"]["protocol_version"],
        22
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
        ash_core::ItemId::new(),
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
        object!({ "protocol_version":22}),
    )
    .await;
    response(&mut socket, "init").await;
    send_rpc(
        &mut socket,
        "sub",
        "subscription/subscribe",
        object!({"scope":{"kind":"session","session_id":id}}),
    )
    .await;
    assert_eq!(response(&mut socket, "sub").await["result"], Value::Null);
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
    let execution = app.session(id).await.unwrap().active_turn_id.unwrap();
    let directory = rpc_page(
        &mut socket,
        "session/timeline",
        object!({"observed_session_id":id,"branch_id":app.session(id).await.unwrap().session.selected_branch_id,"session_id":id,"turn_id":execution,"position":{"kind":"latest"}}),
    )
    .await;
    let group = directory["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "group" && row["active"] == true)
        .unwrap();
    let page = rpc_page(
        &mut socket,
        "session/groupItems",
        object!({"observed_session_id":id,"branch_id":app.session(id).await.unwrap().session.selected_branch_id,"session_id":id,"turn_id":execution,
            "group":{"start":group["start"],"end":group["end"]},"position":{"kind":"latest"}}),
    )
    .await;
    let live_part = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["body"]["kind"] == "summary" && item["body"]["phase"] == "running")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .parse::<ash_core::ItemId>()
        .unwrap();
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
        if let Some(id @ ("stop" | "compact")) = value["id"].as_str() {
            responses.insert(id.to_owned(), value);
        }
    }
    assert_eq!(responses["stop"]["result"], Value::Null);
    assert!(responses["compact"].get("error").is_some());
    assert_eq!(
        app.session(id).await.unwrap().last_result,
        Some(ash_core::TurnResult::Cancelled)
    );
    let history = app.export_history(id).await.unwrap();
    let part = history
        .iter()
        .flat_map(|(_, items)| items)
        .find(|item| item.id == live_part)
        .unwrap();
    assert!(matches!(
        part.body,
        ash_core::ItemBody::Summary {
            progress: ash_core::ItemSummary::Cancelled { .. }
        }
    ));
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}
struct TerminalBatchModel {
    compact: CompactHold,
    first: std::sync::atomic::AtomicBool,
    release: Arc<tokio::sync::Notify>,
}
impl ModelClient for TerminalBatchModel {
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
            futures::stream::iter([Ok(ModelEvent::Text("start".into()))])
                .chain(futures::stream::once(async move {
                    release.notified().await;
                    // JSON escaping makes the public message exceed its 8 MiB budget.
                    Ok(ModelEvent::Text("\"".repeat(5 * 1024 * 1024)))
                }))
                .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                    StopReason::EndTurn,
                ))])),
        ))
    }
}
#[tokio::test]
async fn oversized_detail_does_not_close_socket_while_batch_is_pending() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(TerminalBatchModel {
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
        ash_core::ItemId::new(),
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
        object!({"protocol_version":22}),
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
    assert_eq!(
        response(&mut socket, "affected").await["result"],
        Value::Null
    );
    app.followup(
        app.session(affected)
            .await
            .unwrap()
            .session
            .selected_branch_id,
        ash_core::ItemId::new(),
        "oversized answer".into(),
        None,
    )
    .await
    .unwrap();
    let execution = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(turn) = app.session(affected).await.unwrap().active_turn_id {
                break turn;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let item_id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let page = rpc_page(
                &mut socket,
                "session/timeline",
                object!({"observed_session_id":affected,"branch_id":app.session(affected).await.unwrap().session.selected_branch_id,"session_id":affected,"turn_id":execution,"position":{"kind":"latest"}}),
            ).await;
            if let Some(item) = page["rows"].as_array().unwrap().iter()
                .filter_map(|row| row.get("item"))
                .find(|item| item["body"]["kind"] == "message" && item["body"]["source"]["kind"] == "assistant")
            {
                break item["id"].clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    let branch = app
        .session(affected)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let detail = object!({"observed_session_id":affected,"session_id":affected,"branch_id":branch,"item_id":item_id});
    send_rpc(&mut socket, "detail", "session/itemDetail", detail.clone()).await;
    assert_eq!(
        response(&mut socket, "detail").await["result"]["id"],
        item_id
    );
    socket
        .send(tokio_tungstenite::tungstenite::Message::Text(
            object!([
                {"jsonrpc":"2.0","id":"projects","method":"project/list","params":{}},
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
    let execution = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(turn) = app.session(affected).await.unwrap().active_turn_id {
                break turn;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        app.turn(execution).await.unwrap().state,
        ash_core::TurnState::Running { .. }
    ));
    model.release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), app.drain(affected))
        .await
        .unwrap()
        .unwrap();
    send_rpc(&mut socket, "oversized", "session/itemDetail", detail).await;
    let result = response(&mut socket, "oversized").await;
    assert_eq!(result["error"]["data"]["kind"], "ItemTooLarge");
    assert_eq!(result["error"]["data"]["item_id"], item_id);
    app.stop(compacting).await.unwrap();
    socket.close(None).await.unwrap();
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
        ash_core::ItemId::new(),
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
        object!({"protocol_version":22}),
    )
    .await;
    assert!(response(&mut socket, "init").await.get("error").is_none());
    let history = app.export_history(id).await.unwrap();
    let (turn, items) = history.last().unwrap();
    assert!(items.iter().any(|item| matches!(&item.body,
        ash_core::ItemBody::ContextBaseline { values, .. } if values.iter().any(|value| matches!(&value.update,
            ash_core::ContextUpdate::Instructions { files } if files.iter().any(|file| file.body == "Local instructions"))))));
    let tool = items
        .iter()
        .find(|item| matches!(&item.body, ash_core::ItemBody::Tool { .. }))
        .unwrap();
    let branch = app.session(id).await.unwrap().session.selected_branch_id;
    for (request_id, session) in [
        ("detail-page", id),
        ("foreign-detail", ash_core::SessionId::new()),
    ] {
        send_rpc(
            &mut socket,
            request_id,
            "session/itemDetail",
            object!({
                "observed_session_id":id, "branch_id":branch,
                "session_id":session, "item_id":tool.id
            }),
        )
        .await;
        let result = response(&mut socket, request_id).await;
        if request_id == "foreign-detail" {
            assert_eq!(result["error"]["data"]["kind"], "NotFound");
        } else {
            let body = &result["result"]["body"];
            assert_eq!(
                body["input"],
                object!({"path":"result.txt","content":"recorded line\n"})
            );
            assert!(body["result"].to_string().contains("result.txt"));
        }
    }
    send_rpc(
        &mut socket,
        "sub",
        "subscription/subscribe",
        object!({"scope":{"kind":"session","session_id":id}}),
    )
    .await;
    assert_eq!(response(&mut socket, "sub").await["result"], Value::Null);
    let snapshot = rpc_page(&mut socket, "session/read", object!({"session_id":id})).await;
    assert!(!snapshot.to_string().contains("context_baseline"));
    let directory = rpc_page(
        &mut socket,
        "session/timeline",
        object!({"observed_session_id":id,"branch_id":branch,
            "session_id":id,"turn_id":turn.id,"position":{"kind":"latest"}}),
    )
    .await;
    assert!(!directory.to_string().contains("context_baseline"));
    let group = directory["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| {
            row["kind"] == "group"
                && row["start"]["position"].as_u64().unwrap() <= tool.position
                && tool.position <= row["end"]["position"].as_u64().unwrap()
        })
        .unwrap();
    let page = rpc_page(
        &mut socket,
        "session/groupItems",
        object!({"observed_session_id":id,"branch_id":branch,
            "session_id":id,"turn_id":turn.id,"group":{"start":group["start"],"end":group["end"]},
            "position":{"kind":"latest"}}),
    )
    .await;
    assert!(!page.to_string().contains("context_baseline"));
    let visible = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == tool.id.to_string())
        .unwrap();
    assert_eq!(visible["body"]["kind"], "tool");
    assert_eq!(visible["body"]["resource"]["kind"], "file");
    assert_eq!(visible["body"]["resource"]["path"], "result.txt");
    assert!(visible["body"].get("input").is_none());
    assert!(visible["body"].get("result").is_none());
    send_rpc(
        &mut socket,
        "patch",
        "session/fileChange",
        object!({"session_id":id,"turn_id":turn.id,"position":0}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "patch").await["error"]["code"],
        -32601
    );
    let new_branch = ash_core::BranchId::new();
    let revision = app.session(id).await.unwrap().session.revision;
    let input = items.iter().find(|item| item.position == 0).unwrap();
    app.fork(
        id,
        new_branch,
        Some(ash_core::TurnCursor::ThroughItem {
            turn_id: turn.id,
            item_id: input.id,
        }),
        revision,
    )
    .await
    .unwrap();
    send_rpc(&mut socket, "truncated", "session/itemDetail", object!({"observed_session_id":id,"session_id":id,"branch_id":new_branch,"item_id":tool.id})).await;
    assert_eq!(
        response(&mut socket, "truncated").await["error"]["data"]["kind"],
        "NotFound"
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
async fn large_utf8_bodies_use_bounded_previews_and_lossless_item_details() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded_model(dir.path(), Arc::new(LargeModel)).await;
    let id = ash_core::SessionId::new();
    app.create_session(id, app.projects().await.unwrap()[0].id, None, None)
        .await
        .unwrap();
    for _ in 0..4 {
        app.followup(
            app.session(id).await.unwrap().session.selected_branch_id,
            ash_core::ItemId::new(),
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
        object!({"protocol_version":22}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "init").await["result"]["protocol_version"],
        22
    );
    send_rpc(
        &mut socket,
        "sub",
        "subscription/subscribe",
        object!({"scope":{"kind":"session","session_id":id}}),
    )
    .await;
    assert_eq!(response(&mut socket, "sub").await["result"], Value::Null);
    let snapshot = rpc_page(&mut socket, "session/read", object!({"session_id":id})).await;
    assert!(snapshot.get("turns").is_none());
    let branch = app.session(id).await.unwrap().session.selected_branch_id;
    send_rpc(
        &mut socket,
        "history",
        "session/history",
        object!({
            "session_id":id,"branch_id":branch,"position":{"kind":"latest"}
        }),
    )
    .await;
    let page = response(&mut socket, "history").await;
    assert_eq!(page["result"]["turns"].as_array().unwrap().len(), 4);
    let outputs = page["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| {
            item["body"]["kind"] == "message" && item["body"]["source"]["kind"] == "assistant"
        })
        .collect::<Vec<_>>();
    assert_eq!(outputs.len(), 4);
    for (index, output) in outputs.iter().enumerate() {
        assert_eq!(output["body"]["has_detail"], true);
        assert_eq!(output["body"]["content"][0]["truncated"], true);
        let request_id = format!("large-{index}");
        send_rpc(&mut socket,&request_id,"session/itemDetail",object!({"observed_session_id":id,"session_id":id,"branch_id":branch,"item_id":output["id"]})).await;
        let result = response(&mut socket, &request_id).await;
        assert_eq!(
            result["result"]["body"]["content"][0]["text"],
            "界".repeat(30000)
        );
    }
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
        ash_core::ItemId::new(),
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
    let item: ash_core::ItemId = "00000000-0000-0000-0000-000000000003".parse().unwrap();
    let state = ash_core::TurnState::Finished {
        execution: ash_core::TurnKind::Conversation,
        parent: None,
        started_at: "start".into(),
        finished_at: "end".into(),
        result: ash_core::TurnResult::Stopped(StopReason::EndTurn),
        usage: Default::default(),
        consumed_through: Some(item),
    };
    let public = serde_json::to_value(crate::dto::TurnState::from(&state)).unwrap();
    assert_eq!(public["consumed_through"], item.to_string());
    assert_eq!(public["kind"], "finished");
}

#[tokio::test]
async fn public_message_parts_preserve_images_and_never_expose_provider_continuation() {
    struct PrivateModel;
    impl ModelClient for PrivateModel {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Reasoning("visible thought".into())),
                Ok(ModelEvent::Continuation(ash_core::Continuation {
                    tools_hash: None,
                    protocol: "openai".into(),
                    model: "model".into(),
                    data: object!({"signature":"provider-private-secret"}),
                })),
                Ok(ModelEvent::Text("answer".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let app = embedded_model(dir.path(), Arc::new(PrivateModel)).await;
    let session = ash_core::SessionId::new();
    app.create_session(session, app.projects().await.unwrap()[0].id, None, None)
        .await
        .unwrap();
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let input = ash_core::ItemId::new();
    app.followup(
        branch,
        input,
        ash_core::Input {
            content: vec![ash_core::Content::Image {
                media_type: "image/png".into(),
                data: vec![1, 2, 3].into(),
            }],
        },
        None,
    )
    .await
    .unwrap();
    app.drain(session).await.unwrap();
    let history = app.export_history(session).await.unwrap();
    let (turn, items) = history.last().unwrap();
    assert!(items.iter().any(|item| item
        .provider
        .as_ref()
        .is_some_and(|p| p.data.to_string().contains("provider-private-secret"))));
    assert!(items.iter().any(|item| matches!(&item.body, ash_core::ItemBody::Message { content, .. } if content.iter().any(|value| matches!(value, ash_core::MessageContent::Image { data, .. } if data.as_ref() == [1,2,3])))));
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version":22}),
    )
    .await;
    response(&mut socket, "init").await;
    send_rpc(
        &mut socket,
        "missing-debug-session",
        "session/debugTurns",
        object!({"session_id":ash_core::SessionId::new()}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "missing-debug-session").await["error"]["data"]["kind"],
        "NotFound"
    );
    send_rpc(
        &mut socket,
        "old-debug",
        "session/debugItems",
        object!({"subscription_id":"1","request_id":"private-page",
            "session_id":session,"branch_id":branch,"turn_id":turn.id,"position":{"kind":"latest"}}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "old-debug").await["error"]["code"],
        -32602
    );
    send_rpc(
        &mut socket,
        "debug-items",
        "session/debugItems",
        object!({"session_id":session,"branch_id":branch,"turn_id":turn.id,"position":{"kind":"latest"}}),
    )
    .await;
    let page = response(&mut socket, "debug-items").await;
    assert!(!page.to_string().contains("provider-private-secret"));
    let items = page["result"]["items"].as_array().unwrap();
    assert!(items.iter().any(
        |item| item["body"]["kind"] == "reasoning" && item["body"]["text"] == "visible thought"
    ));
    let image = items
        .iter()
        .find(|item| item["id"] == input.to_string())
        .unwrap();
    assert!(image["body"]["content"][0].get("data").is_none());
    assert_eq!(image["body"]["content"][0]["media_type"], "image/png");
    send_rpc(
        &mut socket,
        "sub",
        "subscription/subscribe",
        object!({"scope":{"kind":"session","session_id":session}}),
    )
    .await;
    assert_eq!(response(&mut socket, "sub").await["result"], Value::Null);
    let snapshot = rpc_page(&mut socket, "session/read", object!({"session_id":session})).await;
    assert!(!snapshot.to_string().contains("provider-private-secret"));
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}

struct ThreadReplyModel;
impl ModelClient for ThreadReplyModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, _) = request.context.current().unwrap();
        let text = input.text();
        assert!(!text.contains("unapproved-discovery-content"));
        let system = request.system.as_deref().unwrap();
        assert!(system.contains("shared Bot workspace instructions"));
        let target = if text.contains("secret-private-content") {
            assert!(!format!("{:?}", request.context).contains("other-private-content"));
            "private reply"
        } else {
            assert!(text.contains("other-private-content"));
            assert!(!format!("{:?}", request.context).contains("secret-private-content"));
            "other reply"
        };
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text(target.into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn bot_threads_share_workspace_but_keep_history_and_replies_separate() {
    use ash_app::{BotConfiguration, ChannelInput, ChannelTransport, CreateBot};
    let directory = tempfile::tempdir().unwrap();
    let app = embedded_model(directory.path(), Arc::new(ThreadReplyModel)).await;
    let router = router(app.clone());
    let owner = ash_core::SessionId::new();
    let bot = app
        .create_bot(CreateBot {
            id: owner,
            config: BotConfiguration {
                name: "Multi-conversation Bot".into(),
                model: None,
                profile: ash_app::BotProfile::builtin().unwrap(),
                allowed_projects: vec![],
                enabled: true,
            },
        })
        .await
        .unwrap();
    std::fs::write(
        bot.workspace.directory.join("AGENTS.md"),
        "shared Bot workspace instructions",
    )
    .unwrap();
    let transport = ChannelTransport::Qq {
        app_id: "fixture-account".into(),
    };
    let (account, version) =
        channels::save_test_account(&app, owner, transport, "test-credential").await;
    app.stop(owner).await.unwrap();
    for (conversation, sender, text) in [
        (
            "c2c:private-member",
            "private-member",
            "secret-private-content",
        ),
        ("c2c:other-member", "other-member", "other-private-content"),
    ] {
        let mut input = ChannelInput {
            external_id: "same-platform-message-id".into(),
            conversation: conversation.into(),
            sender: "unauthorized-sender".into(),
            reply_context: None,
            input: ash_core::Input::user(text),
        };
        assert!(app
            .receive_from_account(
                account.clone(),
                Some(version.clone()),
                input.clone(),
                "Channel Chat".into()
            )
            .await
            .unwrap()
            .is_none());
        input.sender = sender.into();
        assert!(
            app.receive_from_account(
                account.clone(),
                Some(version.clone()),
                input,
                "Channel Chat".into()
            )
            .await
            .unwrap()
            .unwrap()
            .fresh
        );
    }
    let bindings = app.channels().await.unwrap();
    let private = bindings
        .iter()
        .find(|binding| binding.conversation == "c2c:private-member")
        .unwrap();
    let other = bindings
        .iter()
        .find(|binding| binding.conversation == "c2c:other-member")
        .unwrap();
    assert_ne!(private.bot_id, other.bot_id);
    assert_eq!(app.bots().await.unwrap().len(), 1);
    assert_eq!(app.bot(owner).await.unwrap().threads.len(), 2);
    assert!(app.bot(other.bot_id).await.is_err());
    assert_eq!(
        app.workspace(private.bot_id).await.unwrap().id,
        bot.workspace.id
    );
    assert_eq!(
        app.workspace(other.bot_id).await.unwrap().id,
        bot.workspace.id
    );
    let other_owner = json(
        request(
            &router,
            "GET",
            &format!("/api/bot-sessions/{}/bot", other.bot_id),
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(other_owner["session"]["id"], owner.to_string());
    assert!(app.claim_delivery().await.unwrap().is_none());
    assert!(app
        .bot(owner)
        .await
        .unwrap()
        .threads
        .iter()
        .all(|thread| thread.last_received_at.is_some()));
    app.set_bot_enabled(owner, true).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while app.deliveries(None).await.unwrap().len() != 2 {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("each conversation produced a queued reply");
    let outgoing = app.deliveries(None).await.unwrap();
    assert!(outgoing.iter().any(|reply| reply.channel_id == private.id
        && reply.conversation == "c2c:private-member"
        && reply.text == "private reply"));
    assert!(outgoing.iter().any(|reply| reply.channel_id == other.id
        && reply.conversation == "c2c:other-member"
        && reply.text == "other reply"));
    app.shutdown().await.unwrap();
    let reopened = embedded(directory.path()).await;
    let owner_after_restart = reopened.bot_for_thread(other.bot_id).await.unwrap();
    assert_eq!(owner_after_restart.workspace.id, bot.workspace.id);
    assert_eq!(owner_after_restart.threads.len(), 2);
    assert!(owner_after_restart.configuration.enabled);
    assert_eq!(reopened.deliveries(None).await.unwrap().len(), 2);
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_files_are_browsable_without_showing_the_workspace_in_business_navigation() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path()).await;
    let routes = router(app.clone());
    let id = ash_core::SessionId::new();
    let config =
        object!({"name":"Workspace Bot","model":null,"allowed_projects":[],"enabled":false});
    assert_eq!(
        request(
            &routes,
            "POST",
            "/api/bots",
            object!({"id":id,"config":config})
        )
        .await
        .status(),
        StatusCode::OK
    );
    let bot = app.bot(id).await.unwrap();
    let workspace = bot.workspace.directory.display();
    std::fs::write(bot.workspace.directory.join("notes.md"), "Workspace notes").unwrap();
    assert!(app
        .projects()
        .await
        .unwrap()
        .iter()
        .all(|project| project.id != bot.workspace.id));
    let tree = format!("/api/workspace/tree?directory={workspace}");
    let response = request(&routes, "GET", &tree, Value::Null).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(json(response).await["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "notes.md"));
    let file = request(
        &routes,
        "GET",
        &format!("/api/workspace/file?directory={workspace}&path=notes.md"),
        Value::Null,
    )
    .await;
    assert_eq!(file.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(file.into_body(), 1024).await.unwrap(),
        "Workspace notes"
    );

    app.delete_bot(id, bot.session.session.revision)
        .await
        .unwrap();
    assert!(bot.workspace.directory.join("notes.md").is_file());
    assert_eq!(
        request(&routes, "GET", &tree, Value::Null).await.status(),
        StatusCode::NOT_FOUND,
        "an orphaned workspace without any ordinary session is still hidden"
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn profile_catalog_lists_builtin_definitions_and_does_not_accept_writes() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path()).await;
    let routes = router(app.clone());
    let response = request(&routes, "GET", "/api/profiles", Value::Null).await;
    assert_eq!(response.status(), StatusCode::OK);
    let catalog = json(response).await;
    let names = catalog["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|profile| profile["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names, ["bot", "default", "explore", "review"]);
    assert_eq!(
        catalog["profiles"][0],
        serde_json::to_value(ash_agent::Profile::builtin("bot").unwrap()).unwrap()
    );
    assert_eq!(
        request(&routes, "PUT", "/api/profiles", Value::Null)
            .await
            .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_rest_uses_owned_workspaces_and_rejects_retired_profile_and_project_fields() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path()).await;
    let projects = app.projects().await.unwrap();
    let routes = router(app.clone());
    let id = ash_core::SessionId::new();
    let config = serde_json::json!({"name":"Generic assistant","model":null,"allowed_projects":[],"enabled":false});
    for retired in [
        serde_json::json!({"id":id,"project_id":projects[0].id,"config":config}),
        serde_json::json!({"id":id,"config":{"name":"legacy","profile":{},"model":null,"enabled":false}}),
    ] {
        assert_eq!(
            request(&routes, "POST", "/api/bots", retired)
                .await
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert!(app.bots().await.unwrap().is_empty());
    }
    let mut default_enabled = config.clone();
    default_enabled.as_object_mut().unwrap().remove("enabled");
    let default_id = ash_core::SessionId::new();
    let default_created = request(
        &routes,
        "POST",
        "/api/bots",
        serde_json::json!({"id":default_id,"config":default_enabled}),
    )
    .await;
    assert_eq!(default_created.status(), StatusCode::OK);
    assert_eq!(
        json(default_created).await["configuration"]["enabled"],
        true
    );
    let mut custom = config.clone();
    custom["profile"] = serde_json::json!({"tools":[]});
    let rejected = request(
        &routes,
        "POST",
        "/api/bots",
        serde_json::json!({"id":id,"config":custom}),
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let create = serde_json::json!({"id":id,"config":config});
    let response = request(&routes, "POST", "/api/bots", create.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let created = json(response).await;
    let mut expected = config.clone();
    expected["profile"] = serde_json::to_value(ash_app::BotProfile::builtin().unwrap()).unwrap();
    assert_eq!(created["configuration"], expected);
    assert_eq!(
        created["session"]["workspace_id"],
        created["workspace"]["id"]
    );
    assert_eq!(created["session"]["project_id"], created["workspace"]["id"]);
    assert!(created.get("enabled").is_none());
    assert!(created.get("model_override").is_none());
    assert_eq!(
        app.projects().await.unwrap(),
        projects,
        "internal Bot owners must not enter business navigation"
    );
    let repeated = json(request(&routes, "POST", "/api/bots", create).await).await;
    assert_eq!(repeated, created);
    let resources = request(
        &routes,
        "GET",
        "/api/bots/resources",
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(
        resources.status(),
        StatusCode::OK,
        "new Bot resource discovery cannot require a business project"
    );
    assert_eq!(
        json(resources).await["default_profile"],
        expected["profile"]
    );
    let version = created["session"]["revision"].as_u64().unwrap();
    let old_update = serde_json::json!({"expected_revision":version,"config":{"name":"old","profile":{},"model":null,"enabled":false}});
    assert_eq!(
        request(&routes, "PUT", &format!("/api/bots/{id}"), old_update)
            .await
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(app.bot(id).await.unwrap().session.session.revision, version);
    let uri = format!("/api/bots/{id}");
    let mut selected = config;
    selected["name"] = serde_json::json!("Renamed assistant");
    let updated = request(
        &routes,
        "PUT",
        &uri,
        serde_json::json!({
            "expected_revision":version,"config":selected
        }),
    )
    .await;
    assert_eq!(updated.status(), StatusCode::OK);
    let reloaded = json(request(&routes, "GET", &uri, serde_json::Value::Null).await).await;
    assert_eq!(reloaded["configuration"]["name"], "Renamed assistant");
    assert_eq!(reloaded["configuration"]["profile"], expected["profile"]);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn protocol_twenty_two_rejects_mismatched_versions_and_retired_methods() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path()).await;
    let project = app.projects().await.unwrap()[0].id;
    let session = ash_core::SessionId::new();
    app.create_session(session, project, None, None)
        .await
        .unwrap();
    let (mut socket, server) = rpc_server(app.clone()).await;
    for version in [0, 20, 21, 23] {
        send_rpc(
            &mut socket,
            "old",
            "initialize",
            object!({"protocol_version":version}),
        )
        .await;
        assert_eq!(response(&mut socket, "old").await["error"]["code"], -32602);
    }
    send_rpc(
        &mut socket,
        "new",
        "initialize",
        object!({"protocol_version":22}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "new").await["result"]["protocol_version"],
        22
    );
    let external = ash_core::SessionId::new();
    send_rpc(
        &mut socket,
        "external-create",
        "session/create",
        object!({"session_id":external,"project_id":project,"engine_id":"external"}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "external-create").await["error"]["code"],
        -32602
    );
    assert!(app.session(external).await.is_err());
    send_rpc(
        &mut socket,
        "sub",
        "subscription/subscribe",
        object!({"scope":{"kind":"session","session_id":session}}),
    )
    .await;
    assert_eq!(response(&mut socket, "sub").await["result"], Value::Null);
    let snapshot = rpc_page(&mut socket, "session/read", object!({"session_id":session})).await;
    assert!(snapshot.get("communications").is_none());
    for method in ["session/communications", "session/items"] {
        send_rpc(
            &mut socket,
            "retired",
            method,
            object!({"session_id":session}),
        )
        .await;
        assert_eq!(
            response(&mut socket, "retired").await["error"]["code"],
            -32601
        );
    }
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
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
            config: ash_app::BotConfiguration {
                name: "Detail Bot".into(),
                profile: ash_app::BotProfile::builtin().unwrap(),
                allowed_projects: vec![],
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

    // Configuration comes from the owned current settings, not a mutable template.
    let updated = app
        .update_bot(
            id,
            ash_app::BotConfiguration {
                name: "Updated Bot".into(),
                profile: ash_app::BotProfile::builtin().unwrap(),
                allowed_projects: vec![project],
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
    assert_eq!(detail["configuration"]["enabled"], false);
    assert_eq!(
        detail["configuration"]["allowed_projects"],
        serde_json::json!([project])
    );
    assert_eq!(
        detail["configuration"]["profile"]["skills"],
        serde_json::json!([])
    );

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
    let id = ash_core::SessionId::new();
    let created = app
        .create_bot(ash_app::CreateBot {
            id,
            config: ash_app::BotConfiguration {
                name: "Delete Bot".into(),
                profile: ash_app::BotProfile::builtin().unwrap(),
                allowed_projects: vec![],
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
async fn channel_rest_and_feishu_ingress_keep_platform_messages_off_http() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path()).await;
    let project = app.projects().await.unwrap()[0].id;
    let bot = ash_core::SessionId::new();
    app.create_bot(ash_app::CreateBot {
        id: bot,
        config: ash_app::BotConfiguration {
            name: "Boundary Bot".into(),
            profile: ash_app::BotProfile::builtin().unwrap(),
            allowed_projects: vec![],
            model: None,
            enabled: false,
        },
    })
    .await
    .unwrap();
    let (account, version) = channels::save_test_account(
        &app,
        bot,
        ash_app::ChannelTransport::Feishu {
            app_id: "app-id".into(),
        },
        "feishu-fixture-secret",
    )
    .await;
    let state = WebState::new(app.clone(), CancellationToken::new());
    let ingress = channels::Ingress::new(account.clone(), version);
    let routes = router_with_state(state.clone());
    let bots = json(request(&routes, "GET", "/api/bots", serde_json::Value::Null).await).await;
    assert_eq!(bots["bots"].as_array().unwrap().len(), 1);
    assert!(bots.get("profiles").is_none());
    assert!(bots["bots"][0]["configuration"].is_object());
    assert!(bots["bots"][0]["workspace"]["directory"].is_string());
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

    for (method, path) in [
        ("PUT", "/api/channels/feishu"),
        ("DELETE", "/api/channels/feishu"),
        ("POST", "/api/channels/feishu/input"),
    ] {
        assert_eq!(
            request(&routes, method, path, Value::Null).await.status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }
    assert_eq!(
        request(
            &routes,
            "POST",
            "/channels/feishu/feishu",
            serde_json::json!({"type": "url_verification", "challenge": "c", "token": "old-token"}),
        )
        .await
        .status(),
        StatusCode::METHOD_NOT_ALLOWED,
    );

    let event = |sender_type: &str, sender: &str, chat: &str, chat_type: &str, message_id: &str| {
        serde_json::json!({
            "header": { "event_type": "im.message.receive_v1" },
            "event": {
                "sender": { "sender_type": sender_type, "sender_id": { "open_id": sender } },
                "message": {
                    "message_id": message_id,
                    "chat_id": chat,
                    "chat_type": chat_type,
                    "message_type": "text",
                    "content": serde_json::json!({ "text": "hello" }).to_string()
                }
            }
        })
    };
    for ignored in [
        event("user", "ou_sender", "oc_group", "group", "om_group"),
        event("app", "ou_sender", "oc_1", "p2p", "om_bot"),
    ] {
        assert!(channels::ingest_feishu_authenticated(&state, &ingress, ignored).await);
    }
    assert!(app.channels().await.unwrap().is_empty());
    let accepted = event("user", "ou_sender", "oc_1", "p2p", "om_accepted");
    assert!(channels::ingest_feishu_authenticated(&state, &ingress, accepted.clone()).await);
    assert!(channels::ingest_feishu_authenticated(&state, &ingress, accepted).await);
    assert!(
        channels::ingest_feishu_authenticated(
            &state,
            &ingress,
            event("user", "ou_sender", "oc_new", "p2p", "om_next")
        )
        .await
    );
    let binding = app.channels().await.unwrap().remove(0);
    assert_eq!(app.session(binding.bot_id).await.unwrap().queued, 2);
    let listing = json(request(&routes, "GET", "/api/channels", Value::Null).await).await;
    assert_eq!(listing[0]["conversation"], "p2p:ou_sender");
    assert!(listing[0].get("allowed_senders").is_none());
    assert!(
        channels::ingest_feishu_authenticated(
            &state,
            &ingress,
            event("user", "ou_second", "oc_1", "p2p", "om_second")
        )
        .await
    );
    assert_eq!(app.bot(bot).await.unwrap().threads.len(), 2);

    app.delete_bot_auto_account(bot, account.transport.account_id().unwrap())
        .await
        .unwrap();
    assert!(
        channels::ingest_feishu_authenticated(
            &state,
            &ingress,
            event("user", "ou_sender", "oc_stale", "p2p", "om_stale")
        )
        .await
    );
    assert_eq!(app.session(binding.bot_id).await.unwrap().queued, 2);
    assert_eq!(app.bot(bot).await.unwrap().threads.len(), 2);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_start_returns_stable_receipt_and_rejects_changed_input() {
    let dir = tempfile::tempdir().unwrap();
    let app = embedded(dir.path()).await;
    let project = app.projects().await.unwrap()[0].id;
    let session = ash_core::SessionId::new();
    let item = ash_core::ItemId::new();
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version":22}),
    )
    .await;
    assert!(response(&mut socket, "init").await.get("error").is_none());
    let params = object!({"session_id":session,"project_id":project,"model":"test/model","input_item_id":item,"input":{"content":[{"kind":"text","text":"hello"}]}});
    send_rpc(&mut socket, "start", "session/start", params.clone()).await;
    let first = response(&mut socket, "start").await;
    assert_eq!(first["result"]["session_id"], session.to_string());
    assert_eq!(first["result"]["input_item_id"], item.to_string());
    assert!(first["result"]["branch_id"].as_str().is_some());
    send_rpc(&mut socket, "retry", "session/start", params.clone()).await;
    assert_eq!(
        response(&mut socket, "retry").await["result"],
        first["result"]
    );
    let mut changed = params;
    changed["input"]["content"][0]["text"] = "different".into();
    send_rpc(&mut socket, "conflict", "session/start", changed).await;
    assert!(response(&mut socket, "conflict")
        .await
        .get("error")
        .is_some());
    app.shutdown().await.unwrap();
    server.abort();
}
