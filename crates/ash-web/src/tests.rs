mod bot_management;
mod bot_schedules;
mod model_discovery;
#[cfg(unix)]
mod terminal;

use super::fixture_router as router;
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
async fn negotiates_gzip_for_large_static_assets() {
    use std::io::Read;

    let dist = tempfile::tempdir().unwrap();
    let text = "const value = 'compressible';\n".repeat(200);
    std::fs::write(dist.path().join("index.html"), "small entry").unwrap();
    std::fs::write(dist.path().join("main.js"), &text).unwrap();
    let assets = assets::WebAssets::load(dist.path()).unwrap();
    let routes = with_assets(Router::new(), assets);
    let (app, _) = App::session_fixture(Arc::new(TestModel)).await.unwrap();
    let app = Arc::new(app);
    let routes = finish_model_router(routes, app.clone(), CancellationToken::new()).unwrap();
    for (path, encoding, compressed) in [
        ("/main.js", "br, gzip", true),
        ("/main.js", "gzip;q=0", false),
        ("/main.js", "identity", false),
        ("/", "gzip", false),
    ] {
        let request = Request::builder()
            .uri(path)
            .header(header::ACCEPT_ENCODING, encoding)
            .body(Body::empty())
            .unwrap();
        let response = routes.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers.contains_key(header::CONTENT_ENCODING), compressed);
        if path == "/main.js" {
            assert_eq!(headers[header::VARY], "accept-encoding");
        }
        let body = to_bytes(response.into_body(), 8192).await.unwrap();
        if compressed {
            assert!(body.len() < text.len());
            let mut decoded = String::new();
            flate2::read::GzDecoder::new(&body[..])
                .read_to_string(&mut decoded)
                .unwrap();
            assert_eq!(decoded, text);
        } else if path == "/main.js" {
            assert_eq!(body, text.as_bytes());
        } else {
            assert_eq!(body, "small entry");
        }
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_router_serves_normal_index_without_host_settings_or_workspace_access() {
    use serde_json::Value;

    let dist = tempfile::tempdir().unwrap();
    std::fs::write(dist.path().join("flat.html"), "obsolete entry").unwrap();
    let (app, _) = App::session_fixture(Arc::new(TestModel)).await.unwrap();
    let app = Arc::new(app);
    let shutdown = CancellationToken::new();
    let err = model_router(app.clone(), dist.path(), shutdown.clone()).unwrap_err();
    assert!(err.to_string().contains("expected a regular index.html"));
    std::fs::write(dist.path().join("index.html"), "normal entry").unwrap();
    let routes = model_router(app.clone(), dist.path(), shutdown).unwrap();

    for path in ["/", "/sessions/example", "/index.html"] {
        let response = request(&routes, "GET", path, Value::Null).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
        assert_eq!(
            to_bytes(response.into_body(), 128).await.unwrap(),
            "normal entry"
        );
    }
    let profiles = request(&routes, "GET", "/api/profiles", Value::Null).await;
    assert_eq!(profiles.status(), StatusCode::OK);
    assert!(!json(profiles).await["profiles"]
        .as_array()
        .unwrap()
        .is_empty());
    for (path, write) in [
        ("/api/settings/models", "PUT"),
        ("/api/settings/extensions", "PUT"),
        ("/api/settings/skills", "POST"),
    ] {
        let settings = request(&routes, "GET", path, Value::Null).await;
        assert_eq!(settings.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(json(settings).await["error"]
            .as_str()
            .unwrap()
            .contains("unavailable"));
        assert_eq!(
            request(&routes, write, path, Value::Null).await.status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }
    for path in [
        "/api/settings/models/discover",
        "/api/settings/skills/reload",
    ] {
        assert_eq!(
            request(&routes, "POST", path, Value::Null).await.status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }
    for path in ["/api/workspace/tree", "/assets/missing.js"] {
        assert_eq!(
            request(&routes, "GET", path, Value::Null).await.status(),
            StatusCode::NOT_FOUND
        );
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn authenticated_model_router_guards_host_routes_and_websocket() {
    let directory = tempfile::tempdir().unwrap();
    let dist = tempfile::tempdir().unwrap();
    std::fs::write(dist.path().join("index.html"), "normal entry").unwrap();
    std::fs::write(directory.path().join("readme.txt"), "fixture contents").unwrap();
    let (app, _) = App::session_fixture(Arc::new(TestModel)).await.unwrap();
    app.create_project(directory.path().into(), Some("fixture".into()))
        .await
        .unwrap();
    let app = Arc::new(app);
    let routes = authenticated_model_router(
        app.clone(),
        dist.path(),
        CancellationToken::new(),
        |headers| {
            headers
                .get(header::AUTHORIZATION)
                .is_some_and(|value| value == "Bearer isolated-test")
        },
    )
    .unwrap();

    for (method, path) in [
        ("GET", "/rpc"),
        ("GET", "/api/workspace/tree"),
        ("PUT", "/api/settings/models"),
        ("GET", "/"),
    ] {
        assert_eq!(
            request(&routes, method, path, serde_json::Value::Null)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let mut url = reqwest::Url::parse("http://fixture.test/api/workspace/tree").unwrap();
    url.query_pairs_mut()
        .append_pair("directory", directory.path().to_str().unwrap());
    let response = routes
        .clone()
        .oneshot(
            Request::builder()
                .uri(url.as_str())
                .header(header::AUTHORIZATION, "Bearer isolated-test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 16384).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("readme.txt"));
    let response = routes
        .oneshot(
            Request::builder()
                .uri(url.as_str())
                .header(header::AUTHORIZATION, "Bearer isolated-test")
                .header(header::ORIGIN, "https://outside.example")
                .header(header::HOST, "fixture.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    app.shutdown().await.unwrap();
}

#[cfg(feature = "embedded-ui")]
#[tokio::test]
async fn embedded_operator_serves_the_same_authenticated_ui_and_catalog() {
    use serde_json::json;
    use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Error};

    let (app, project) = App::session_fixture(Arc::new(TestModel)).await.unwrap();
    let app = Arc::new(app);
    let credentials = "Bearer embedded-fixture";
    let routes =
        authenticated_embedded_model_router(app.clone(), CancellationToken::new(), move |h| {
            h.get(header::AUTHORIZATION)
                .is_some_and(|value| value == credentials)
        })
        .unwrap();
    let authorized = |path: &str| {
        Request::builder()
            .uri(path)
            .header(header::AUTHORIZATION, credentials)
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        request(&routes, "GET", "/sessions/example", json!(null))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    for path in ["/", "/sessions/example"] {
        let page = routes.clone().oneshot(authorized(path)).await.unwrap();
        assert_eq!(page.status(), StatusCode::OK);
        assert_eq!(page.headers()[header::CACHE_CONTROL], "no-cache");
        let body = to_bytes(page.into_body(), 128 * 1024).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("id=\"root\""));
    }
    let chunk_path = assets::ASSETS
        .iter()
        .find(|(path, _, _)| path.starts_with("/assets/") && path.ends_with(".js"))
        .unwrap()
        .0;
    let chunk = routes
        .clone()
        .oneshot(authorized(chunk_path))
        .await
        .unwrap();
    assert_eq!(chunk.status(), StatusCode::OK);
    assert_eq!(
        chunk.headers()[header::CACHE_CONTROL],
        "public, max-age=31536000, immutable"
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let url = format!("ws://{address}/rpc");
    assert!(matches!(tokio_tungstenite::connect_async(&url).await,
        Err(Error::Http(response)) if response.status() == StatusCode::UNAUTHORIZED));
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert(header::AUTHORIZATION, credentials.parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let init = rpc_page(&mut socket, "initialize", json!({"protocol_version":23})).await;
    assert_eq!(init["host_resources"], true);
    let catalog = rpc_page(&mut socket, "watch/open", json!({"kind":"catalog"})).await;
    assert_eq!(catalog["projects"][0]["id"], json!(project));
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn terminal_rpc_requires_an_authenticated_host() {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("index.html"), "normal entry").unwrap();
    let (app, _) = App::session_fixture(Arc::new(TestModel)).await.unwrap();
    let project = app
        .create_project(directory.path().into(), Some("fixture".into()))
        .await
        .unwrap();
    let app = Arc::new(app);
    let shutdown = CancellationToken::new();
    let regular = model_router(app.clone(), directory.path(), shutdown.clone()).unwrap();
    let operator =
        authenticated_model_router(app.clone(), directory.path(), shutdown.clone(), |headers| {
            headers
                .get(header::AUTHORIZATION)
                .is_some_and(|value| value == "Bearer isolated-test")
        })
        .unwrap();
    for (routes, trusted) in [(regular, false), (operator, true)] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let mut request = format!("ws://{address}/rpc").into_client_request().unwrap();
        if trusted {
            request.headers_mut().insert(
                header::AUTHORIZATION,
                "Bearer isolated-test".parse().unwrap(),
            );
        }
        let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        let init = rpc_page(
            &mut socket,
            "initialize",
            serde_json::json!({"protocol_version":23}),
        )
        .await;
        let project = serde_json::json!({"project_id":project.id});
        if trusted {
            assert_eq!(init["host_resources"], true);
            assert_eq!(
                rpc_page(&mut socket, "terminal/list", project).await,
                serde_json::json!([])
            );
        } else {
            assert!(init.get("host_resources").is_none());
            send_rpc(&mut socket, "terminal", "terminal/list", project).await;
            assert_eq!(
                response(&mut socket, "terminal").await["error"]["code"],
                -32601
            );
        }
        socket.close(None).await.unwrap();
        server.abort();
    }
    app.shutdown().await.unwrap();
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
    assert!(app
        .open_catalog()
        .await
        .unwrap()
        .snapshot()
        .sessions
        .is_empty());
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
    let nested_router = super::fixture_router(embedded(&nested).await);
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
    let independent = super::fixture_router(embedded(external_project.path()).await);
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
async fn workspace_git_history_paginates_a_pinned_merge_and_returns_diffs() {
    let directory = tempfile::tempdir().unwrap();
    async fn git(directory: &std::path::Path, args: &[&str]) {
        assert!(tokio::process::Command::new("git")
            .current_dir(directory)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgSign=false"
            ])
            .args(args)
            .stdout(std::process::Stdio::null())
            .status()
            .await
            .unwrap()
            .success());
    }
    async fn commit(directory: &std::path::Path, message: &str) {
        git(directory, &["commit", "-m", message]).await;
    }
    git(directory.path(), &["init", "-b", "main"]).await;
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
    let log = format!(
        "/api/workspace/git/log?directory={}&limit=2",
        directory.path().display()
    );
    let page = json(request(&routes, "GET", &log, serde_json::Value::Null).await).await;
    assert_eq!(page["root"], directory.path().to_str().unwrap());
    let commits = page["commits"].as_array().unwrap();
    assert_eq!(commits.len(), 2);
    assert!(page.get("has_more").is_none());
    let merge = &commits[0];
    assert_eq!(merge["subject"], "merge commit");
    assert_eq!(merge["parents"].as_array().unwrap().len(), 2);
    assert!(merge["refs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|name| name.as_str().unwrap().contains("HEAD")));
    let cursor = page["next_cursor"].as_str().unwrap();

    git(
        directory.path(),
        &["commit", "--allow-empty", "-m", "new HEAD"],
    )
    .await;

    let next = json(
        request(
            &routes,
            "GET",
            &format!("{log}&cursor={cursor}"),
            serde_json::Value::Null,
        )
        .await,
    )
    .await;
    let subjects: Vec<_> = commits
        .iter()
        .chain(next["commits"].as_array().unwrap())
        .map(|commit| commit["subject"].as_str().unwrap())
        .collect();
    assert_eq!(
        subjects,
        ["merge commit", "side commit", "main commit", "root commit"]
    );
    assert_eq!(next.get("next_cursor"), Some(&serde_json::Value::Null));
    assert!(next["commits"][1]["parents"].as_array().unwrap().is_empty());
    let latest = json(request(&routes, "GET", &log, serde_json::Value::Null).await).await;
    assert_eq!(latest["commits"][0]["subject"], "new HEAD");

    let hash = merge["hash"].as_str().unwrap();
    for malformed in [
        "--all:1".to_owned(),
        "deadbeef:1".to_owned(),
        format!("{hash}:-1"),
        format!("{hash}:2147483648"),
        format!("{hash}:1:2"),
    ] {
        let rejected = request(
            &routes,
            "GET",
            &format!("{log}&cursor={malformed}"),
            serde_json::Value::Null,
        )
        .await;
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST, "{malformed}");
        assert_eq!(json(rejected).await["error"], "无法预览：无效的历史游标");
    }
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
    let mut history = json(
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
    assert_eq!(history["root"], empty.path().to_str().unwrap());
    history["root"] = "<root>".into();
    insta::assert_json_snapshot!(history, @r#"
    {
      "commits": [],
      "next_cursor": null,
      "root": "<root>"
    }
    "#);
}

#[tokio::test]
async fn workspace_git_history_paginates_sha256_beyond_one_thousand_commits() {
    use std::io::{Seek, Write};
    use std::process::Stdio;
    use tokio::process::Command;

    let directory = tempfile::tempdir().unwrap();
    assert!(Command::new("git")
        .current_dir(directory.path())
        .args(["init", "-b", "main", "--object-format=sha256"])
        .stdout(Stdio::null())
        .status()
        .await
        .unwrap()
        .success());
    let mut fixture = tempfile::tempfile().unwrap();
    for second in 1..=1002 {
        let subject = format!("commit {second}");
        writeln!(
            fixture,
            "commit refs/heads/main\ncommitter Fixture <fixture@example.invalid> {second} +0000\ndata {}\n{subject}\n",
            subject.len()
        )
        .unwrap();
    }
    fixture.rewind().unwrap();
    assert!(Command::new("git")
        .current_dir(directory.path())
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::from(fixture))
        .status()
        .await
        .unwrap()
        .success());

    let routes = router(embedded(directory.path()).await);
    let log = format!(
        "/api/workspace/git/log?directory={}",
        directory.path().display()
    );
    let first = json(
        request(
            &routes,
            "GET",
            &format!("{log}&limit=2000"),
            serde_json::Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(first["commits"].as_array().unwrap().len(), 1000);
    let cursor = first["next_cursor"].as_str().unwrap();
    let next = json(
        request(
            &routes,
            "GET",
            &format!("{log}&cursor={cursor}"),
            serde_json::Value::Null,
        )
        .await,
    )
    .await;
    let subjects: Vec<_> = next["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|commit| commit["subject"].as_str().unwrap())
        .collect();
    assert_eq!(subjects, ["commit 2", "commit 1"]);
    assert_eq!(next.get("next_cursor"), Some(&serde_json::Value::Null));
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
#[tokio::test]
async fn rpc_only_compresses_large_replies_when_negotiated() {
    use tokio_tungstenite::{tungstenite::client::IntoClientRequest, MaybeTlsStream};

    let (app, _) = App::session_fixture(Arc::new(TestModel)).await.unwrap();
    let app = Arc::new(app);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/rpc", listener.local_addr().unwrap());
    let routes = super::router(app.clone()).unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    for negotiate in [false, true] {
        let mut request = url.as_str().into_client_request().unwrap();
        if negotiate {
            request.headers_mut().insert(
                header::SEC_WEBSOCKET_EXTENSIONS,
                "permessage-deflate; client_max_window_bits"
                    .parse()
                    .unwrap(),
            );
        }
        let (mut socket, handshake) = tokio_tungstenite::connect_async(request).await.unwrap();
        let extension = handshake.headers().get(header::SEC_WEBSOCKET_EXTENSIONS);
        assert_eq!(extension.is_some(), negotiate);
        if let Some(value) = extension {
            let value = value.to_str().unwrap();
            assert!(value.contains("permessage-deflate"));
            assert!(value.contains("server_no_context_takeover"));
            assert!(value.contains("client_no_context_takeover"));
        }
        // Tungstenite only accepts plain frames. A small reply must still decode.
        let init = rpc_page(&mut socket, "initialize", object!({"protocol_version":23})).await;
        assert_eq!(init["protocol_version"], 23);
        // The echoed request ID puts this reply over the compression threshold.
        send_rpc(&mut socket, &"x".repeat(2048), "model/list", object!({})).await;
        let MaybeTlsStream::Plain(stream) = socket.get_ref() else {
            unreachable!()
        };
        let mut first = [0_u8];
        let count = tokio::time::timeout(Duration::from_secs(5), stream.peek(&mut first))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(first[0] & 0x40 != 0, negotiate, "RSV1 compression bit");
    }
    server.abort();
    app.shutdown().await.unwrap();
}

async fn rpc_server(app: Arc<App>) -> (Socket, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            finish_model_router(public_routes(), app, CancellationToken::new()).unwrap(),
        )
        .await
        .unwrap();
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

async fn item_fixture(dir: &std::path::Path) -> (Arc<App>, ash_core::ProjectId) {
    let models = ash_app::Models::from_config(
        serde_json::from_value(object!({
            "providers":{"test":{"models":{"model":{"protocol":"openai","context_window":8192}}}}
        }))
        .unwrap(),
    )
    .unwrap();
    let app = Arc::new(
        App::start_flat_preview(
            dir.join("preview"),
            "test/model".into(),
            Arc::new(TestModel),
            8192,
            Arc::new(models),
            false,
        )
        .await
        .unwrap(),
    );
    let project = app.create_project(dir.to_owned(), None).await.unwrap();
    (app, project.id)
}
#[tokio::test]
async fn jsonrpc_parse_errors_batches_and_notifications_obey_standard_envelopes() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = item_fixture(dir.path()).await;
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
        object!({ "protocol_version":23}),
    )
    .await;
    response(&mut socket, "init").await;
    let batch = object!([{ "jsonrpc":"2.0","method":"project/create","params":{ "directory":"/must-not-be-created"} } ,{ "jsonrpc":"2.0","id":1,"method":"model/list"} ,{ "jsonrpc":"2.0","id":"unknown","method":"missing"} ]);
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
    assert!(result[0]["result"]["choices"].is_array());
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
        object!({"protocol_version": 23}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "init").await["result"]["protocol_version"],
        23
    );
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
    let routes = router(app.clone());
    let config = serde_json::json!({"providers":{"test":{"base_url":base_url,"api_key":"updated-fixture-key","models":{"renamed-model":{"protocol":"openai","context_window":16000}}}}});
    assert_eq!(
        request(&routes, "PUT", "/api/settings/models", config)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    app.start_session(
        session,
        project.id,
        "test/renamed-model".into(),
        ash_core::ItemId::new(),
        "check the new connection".into(),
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
        app.read_session(session)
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
async fn protocol_twenty_three_rejects_mismatched_versions_and_retired_methods() {
    let directory = tempfile::tempdir().unwrap();
    let (app, project) = item_fixture(directory.path()).await;
    let (mut socket, server) = rpc_server(app.clone()).await;
    for version in [0, 20, 21, 22, 24] {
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
        object!({"protocol_version":23}),
    )
    .await;
    assert_eq!(
        response(&mut socket, "new").await["result"]["protocol_version"],
        23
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
    for method in [
        "subscription/subscribe",
        "session/timeline",
        "session/groupItems",
        "session/debugTurns",
        "session/debugItems",
        "session/debugItemDetail",
        "session/fork",
        "session/edit",
        "session/regenerate",
        "goal/read",
        "goal/update",
        "session/communications",
        "session/items",
        "goal/arm",
    ] {
        send_rpc(&mut socket, "retired", method, object!({})).await;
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
async fn session_start_returns_stable_receipt_and_rejects_changed_input() {
    let dir = tempfile::tempdir().unwrap();
    let (app, project) = item_fixture(dir.path()).await;
    let session = ash_core::SessionId::new();
    let item = ash_core::ItemId::new();
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version":23}),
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

#[tokio::test]
async fn history_distinguishes_an_empty_snapshot_from_the_current_head() {
    let dir = tempfile::tempdir().unwrap();
    let (app, project) = item_fixture(dir.path()).await;
    let session = ash_core::SessionId::new();
    let input = ash_core::ItemId::new();
    let branch = app
        .start_session(
            session,
            project,
            "test/model".into(),
            input,
            ash_core::Input::user("hello"),
        )
        .await
        .unwrap();
    app.drain(session).await.unwrap();
    let (mut socket, server) = rpc_server(app.clone()).await;
    send_rpc(
        &mut socket,
        "init",
        "initialize",
        object!({"protocol_version":23}),
    )
    .await;
    assert!(response(&mut socket, "init").await.get("error").is_none());

    let scope = object!({"session_id":session,"branch_id":branch});
    let mut empty = scope.clone();
    empty["through"] = Value::Null;
    send_rpc(&mut socket, "empty", "session/history", empty).await;
    let page = response(&mut socket, "empty").await;
    assert_eq!(page["result"]["items"], object!([]));
    assert_eq!(page["result"]["more"], false);

    send_rpc(&mut socket, "head", "session/history", scope.clone()).await;
    let page = response(&mut socket, "head").await;
    let items = page["result"]["items"].as_array().unwrap();
    assert!(items.iter().any(|item| item["id"] == input.to_string()));
    assert!(page["result"]["through"].is_string());

    for mut params in [
        object!({"before":"2","after":"1"}),
        object!({"before":null}),
        object!({"limit":0}),
        object!({"limit":51}),
        object!({"position":{"kind":"latest"}}),
    ] {
        params["session_id"] = scope["session_id"].clone();
        params["branch_id"] = scope["branch_id"].clone();
        send_rpc(&mut socket, "invalid", "session/history", params).await;
        assert_eq!(
            response(&mut socket, "invalid").await["error"]["code"],
            -32602
        );
    }
    socket.close(None).await.unwrap();
    server.abort();
    app.shutdown().await.unwrap();
}
