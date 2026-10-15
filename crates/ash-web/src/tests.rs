use super::*;
use ash_core::{Content, Input, SessionEvent, SessionInput, TurnId};

#[test]
fn event_projection_keeps_stream_text() {
    let turn_id = TurnId::new();
    let event = EventResponse::from(SessionEvent::Text {
        turn_id,
        text: "hello".into(),
    });
    let json = serde_json::to_value(event).unwrap();
    assert_eq!(json["kind"], "text");
    assert_eq!(json["turn_id"], turn_id.to_string());
    assert_eq!(json["text"], "hello");
}

#[test]
fn started_projection_preserves_structured_input() {
    let input = SessionInput::from(Input {
        content: vec![Content::Text("inspect".into())],
    });
    let event = EventResponse::from(SessionEvent::Started {
        turn_id: TurnId::new(),
        input: Arc::new(input),
    });
    assert_eq!(
        serde_json::to_value(event).unwrap()["input"]["input"]["content"][0]["Text"],
        "inspect"
    );
}

#[test]
fn local_addr_rejects_invalid_host() {
    assert!(local_addr("not a host", 8080).is_err());
}

use ash_agent::{Agent, Profile, Runtime};
use ash_app::{ModelCatalog, ModelOption, ModelSelection};
use ash_collab::AgentControl;
use ash_core::{
    ModelClient, ModelEvent, ModelId, ModelRequest, ModelStream, ProtocolError, StopReason, Tool,
    ToolCallId, ToolContext, ToolError, ToolOutput,
};
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use tower::ServiceExt;

struct TestModels;

struct FixtureTool;

#[async_trait::async_trait]
impl Tool for FixtureTool {
    fn name(&self) -> &str {
        "fixture_tool"
    }
    fn description(&self) -> &str {
        "Return an isolated browser fixture result without external IO"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }
    async fn execute(
        &self,
        ctx: ToolContext,
        _: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        ctx.run(tokio::time::sleep(Duration::from_millis(1500)))
            .await?;
        Ok("fixture tool completed".into())
    }
}

impl ModelClient for TestModels {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, steps) = request.context.current().unwrap();
        let with_tool = input.text() == "tool fixture";
        if input.text() == "thinking fixture" || (with_tool && steps.is_empty()) {
            return Ok(Box::pin(futures::stream::unfold(
                (0, with_tool),
                |(index, with_tool)| async move {
                    tokio::time::sleep(Duration::from_millis(700)).await;
                    let event = match index {
                        0 => ModelEvent::Reasoning("检查协议状态。\n".repeat(12)),
                        1 => ModelEvent::Reasoning("思考内容逐步可见。\n".into()),
                        2 if with_tool => ModelEvent::ToolCall {
                            id: ToolCallId::new(),
                            name: "fixture_tool".into(),
                            arguments: "{}".into(),
                        },
                        2 => ModelEvent::Reasoning("后续思考不会重新展开。\n".into()),
                        3 if with_tool => ModelEvent::Stop(StopReason::EndTurn),
                        3 => ModelEvent::Text("思考结束，开始回复。\n".into()),
                        4 if with_tool => return None,
                        4 => ModelEvent::Text("后续内容不会覆盖手动展开状态。\n".into()),
                        5 => ModelEvent::Stop(StopReason::EndTurn),
                        _ => return None,
                    };
                    Some((Ok(event), (index + 1, with_tool)))
                },
            )));
        }
        if request.context.current().unwrap().0.text() == "hold" {
            return Ok(Box::pin(futures::stream::pending()));
        }
        if request.context.current().unwrap().0.text() == "stream fixture" {
            return Ok(Box::pin(futures::stream::unfold(0, |index| async move {
                tokio::time::sleep(Duration::from_millis(40)).await;
                match index {
                    0..=39 => Some((
                        Ok(ModelEvent::Text(format!("stream line {index}\n"))),
                        index + 1,
                    )),
                    40 => Some((Ok(ModelEvent::Stop(StopReason::EndTurn)), index + 1)),
                    _ => None,
                }
            })));
        }
        let text = if request.context.current().unwrap().0.text() == "detail fixture" {
            "# Implementation notes\n\nUpdated **message rendering** with `format.js`.\n\n- Clear typography\n- Safe code blocks\n- Copyable output\n\n> Reader position stays stable.\n\n```rust\nfn main() {\n    println!(\"Hello, Ash\");\n}\n```\n\n[Documentation](https://example.com/docs)\n\n<script>window.ashXss = true</script>"
        } else {
            "done"
        };
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text(text.into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

impl ModelCatalog for TestModels {
    fn choices(&self, current: &str) -> Vec<ModelOption> {
        ["test", "other"]
            .into_iter()
            .map(|id| ModelOption {
                id: id.into(),
                name: id.into(),
                provider: "test".into(),
                current: id == current,
                recent: false,
            })
            .collect()
    }
    fn resolve(&self, id: &str) -> anyhow::Result<ModelSelection> {
        Ok(ModelSelection {
            name: id.into(),
            provider: "test".into(),
            protocol: "test".into(),
            context_window: 8192,
        })
    }
}

fn embedded(directory: &std::path::Path) -> Arc<App> {
    embedded_with_control(directory).0
}

fn embedded_with_control(directory: &std::path::Path) -> (Arc<App>, AgentControl) {
    let project = Project {
        directory: directory.into(),
        name: Some("test".into()),
    };
    let config = Agent::new(ModelId::new("test"), vec![Arc::new(FixtureTool)])
        .with_profile(Profile::builtin("default").unwrap())
        .unwrap()
        .config();
    let runtime = Runtime::new(
        Arc::new(TestModels),
        directory.join("journals"),
        |config, _| Agent::new(config.model.clone(), vec![Arc::new(FixtureTool)]).configure(config),
    );
    let control = AgentControl::new(runtime, vec![config.clone()]).unwrap();
    let app = Arc::new(
        App::with_runtime(project, control.clone(), config, Arc::new(TestModels)).unwrap(),
    );
    (app, control)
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

fn project_uri(directory: &std::path::Path) -> String {
    format!("/api/projects?directory={}", directory.display())
}

#[tokio::test]
async fn workspace_preview_reads_registered_project_without_starting_sessions() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir(directory.path().join("src")).unwrap();
    std::fs::write(directory.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(directory.path().join("binary"), b"\0\xff").unwrap();
    let app = embedded(directory.path());
    let router = router(app.clone());
    let uri = |name: &str, path: &str| {
        format!(
            "/api/workspace/{name}?directory={}&path={path}",
            directory.path().display()
        )
    };
    let tree = json(request(&router, "GET", &uri("tree", ""), serde_json::Value::Null).await).await;
    assert_eq!(tree["entries"][0]["name"], "src");
    assert_eq!(tree["entries"][0]["directory"], true);
    let file = json(
        request(
            &router,
            "GET",
            &uri("file", "src/main.rs"),
            serde_json::Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(file["text"], "fn main() {}\n");
    let binary = json(
        request(
            &router,
            "GET",
            &uri("file", "binary"),
            serde_json::Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(binary["binary"], true);
    assert_eq!(
        request(&router, "GET", &uri("file", "src"), serde_json::Value::Null)
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    let outside = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(outside.path(), "outside workspace").unwrap();
    let preview = json(
        request(
            &router,
            "GET",
            &uri("file", outside.path().to_str().unwrap()),
            serde_json::Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(preview["text"], "outside workspace");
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
    assert!(app.active_sessions(&app.projects().await[0]).is_empty());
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
    let router = router(embedded(directory.path()));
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
    let router = router(embedded(directory.path()));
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
    let response = request(&router, "POST", "/api/workspace/edit-diff", serde_json::json!({"directory": directory.path(), "path":"file.txt", "edits":[{"oldText":"before\n", "newText":"after\n"}]})).await;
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
    let nested_router = super::router(embedded(&nested));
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
    let independent = super::router(embedded(external_project.path()));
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

async fn json(response: Response) -> serde_json::Value {
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn http_lifecycle_reuses_actor_and_restores_saved_history() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path());
    let router = router(app.clone());
    let project = serde_json::json!({ "directory": directory.path() });
    let response = request(&router, "POST", "/api/sessions", project.clone()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = json(response).await;
    let id = created["id"].as_str().unwrap();
    let session = app.session(id.parse().unwrap()).unwrap();
    session.submit("seed").await.unwrap().wait().await.unwrap();
    let response = request(
        &router,
        "POST",
        &format!("/api/sessions/{id}/resume"),
        project.clone(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(session.same_actor(&app.session(id.parse().unwrap()).unwrap()));
    let projects = json(
        request(
            &router,
            "GET",
            &project_uri(directory.path()),
            serde_json::Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(projects[0]["sessions"][0]["session_id"], id);
    let response = request(
        &router,
        "POST",
        &format!("/api/sessions/{id}/close"),
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(app.session(id.parse().unwrap()).is_none());
    let response = request(
        &router,
        "POST",
        &format!("/api/sessions/{id}/resume"),
        project,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let resumed = app.session(id.parse().unwrap()).unwrap();
    assert!(!resumed.same_actor(&session));
    assert_eq!(
        resumed.history().await.unwrap().conversation.turns().len(),
        1
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn http_submission_is_idempotent_and_reports_conflicts() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path());
    let session = app.new_session(&app.projects().await[0]).await.unwrap();
    let router = router(app.clone());
    let uri = format!("/api/sessions/{}/messages", session.id());
    let message =
        serde_json::json!({ "submission_id": "browser-1", "input": Input::user("inspect") });
    for _ in 0..2 {
        let response = request(&router, "POST", &uri, message.clone()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(json(response).await["accepted"], true);
    }
    let conflict =
        serde_json::json!({ "submission_id": "browser-1", "input": Input::user("different") });
    assert_eq!(
        request(&router, "POST", &uri, conflict).await.status(),
        StatusCode::CONFLICT
    );
    let empty = serde_json::json!({ "submission_id": "browser-2", "input": Input::user(" ") });
    assert_eq!(
        request(&router, "POST", &uri, empty).await.status(),
        StatusCode::BAD_REQUEST
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn sse_reconnect_starts_with_history_and_shutdown_ends_stream() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path());
    let session = app.new_session(&app.projects().await[0]).await.unwrap();
    session.submit("seed").await.unwrap().wait().await.unwrap();
    let shutdown = CancellationToken::new();
    let router = router_with_shutdown(app.clone(), shutdown.clone());
    let response = request(
        &router,
        "GET",
        &format!("/api/sessions/{}/events", session.id()),
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    let mut body = response.into_body().into_data_stream();
    let baseline = String::from_utf8(body.next().await.unwrap().unwrap().to_vec()).unwrap();
    assert!(baseline.starts_with("event: baseline\n"));
    let data = baseline
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .unwrap();
    let baseline: serde_json::Value = serde_json::from_str(data).unwrap();
    assert_eq!(
        baseline["turns"][0]["input"]["input"]["content"][0]["Text"],
        "seed"
    );
    let events = session.submit("next").await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let next = body.next().await.unwrap().unwrap();
            if String::from_utf8(next.to_vec())
                .unwrap()
                .contains("\"kind\":\"started\"")
            {
                break;
            }
        }
    })
    .await
    .unwrap();
    events.wait().await.unwrap();
    shutdown.cancel();
    assert!(tokio::time::timeout(Duration::from_secs(1), body.next())
        .await
        .unwrap()
        .is_none());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn embedded_assets_and_invalid_session_routes_have_expected_responses() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path());
    let router = router(app.clone());
    for (path, content_type, content) in super::assets::ASSETS {
        let response = request(&router, "GET", path, serde_json::Value::Null).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()[header::CONTENT_TYPE], *content_type);
        assert_eq!(
            response.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );
        if path.starts_with("/assets/") {
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "public, max-age=31536000, immutable"
            );
        }
        assert_eq!(
            to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .as_ref(),
            *content
        );
    }
    assert_eq!(
        request(
            &router,
            "GET",
            "/assets/missing.js",
            serde_json::Value::Null
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&router, "GET", "/", serde_json::Value::Null)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        request(
            &router,
            "GET",
            "/api/sessions/invalid/view",
            serde_json::Value::Null
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            &router,
            "GET",
            &format!("/api/sessions/{}/view", SessionId::new()),
            serde_json::Value::Null
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn rejects_browser_requests_from_other_origins() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path());
    let router = router(app.clone());
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/sessions/{}/close", SessionId::new()))
        .header(header::HOST, "127.0.0.1:8080")
        .header(header::ORIGIN, "https://other.example")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.oneshot(request).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn sse_publishes_child_state_while_root_is_idle() {
    let directory = tempfile::tempdir().unwrap();
    let (app, control) = embedded_with_control(directory.path());
    let root = app.new_session(&app.projects().await[0]).await.unwrap();
    let shutdown = CancellationToken::new();
    let router = router_with_shutdown(app.clone(), shutdown.clone());
    let response = request(
        &router,
        "GET",
        &format!("/api/sessions/{}/events", root.id()),
        serde_json::Value::Null,
    )
    .await;
    let mut body = response.into_body().into_data_stream();
    body.next().await.unwrap().unwrap();
    let created = control
        .create(
            ash_core::ToolContext {
                identity: root.identity(),
                cancellation: CancellationToken::new(),
                deadline: None,
            },
            ash_collab::AgentArgs {
                profile: "default".into(),
                prompt: None,
            },
        )
        .await
        .unwrap();
    let child = control
        .child_session(root.identity(), created.info.id)
        .unwrap();
    child.submit("hold").await.unwrap();
    child.history().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let chunk = String::from_utf8(body.next().await.unwrap().unwrap().to_vec()).unwrap();
            if !chunk.starts_with("event: snapshot\n") {
                continue;
            }
            let data = chunk
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .unwrap();
            let snapshot: serde_json::Value = serde_json::from_str(data).unwrap();
            if snapshot["collaboration"]["agents"][0]["phase"] == "running" {
                assert_eq!(snapshot["phase"], "idle");
                assert_eq!(
                    snapshot["collaboration"]["agents"][0]["id"],
                    child.id().to_string()
                );
                break;
            }
        }
    })
    .await
    .unwrap();
    shutdown.cancel();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn projects_include_empty_active_roots_without_fabricating_saved_history() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path());
    let session = app.new_session(&app.projects().await[0]).await.unwrap();
    let router = router(app.clone());
    let projects = json(
        request(
            &router,
            "GET",
            &project_uri(directory.path()),
            serde_json::Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(projects[0]["sessions"].as_array().unwrap().len(), 0);
    assert_eq!(
        projects[0]["active_sessions"][0]["id"],
        session.id().to_string()
    );
    app.close_session(session.id()).await.unwrap();
    let projects = json(
        request(
            &router,
            "GET",
            &project_uri(directory.path()),
            serde_json::Value::Null,
        )
        .await,
    )
    .await;
    assert!(projects[0]["active_sessions"]
        .as_array()
        .unwrap()
        .is_empty());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn http_project_registration_requires_existing_directories_and_deduplicates() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path());
    let router = router(app.clone());
    let path = directory.path().join("new-project");
    let body = serde_json::json!({ "directory": path, "name": "new" });
    assert_eq!(
        request(&router, "POST", "/api/projects", body.clone())
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert!(!path.exists());
    std::fs::create_dir(&path).unwrap();
    assert_eq!(
        request(&router, "POST", "/api/projects", body.clone())
            .await
            .status(),
        StatusCode::CREATED
    );
    assert_eq!(
        request(&router, "POST", "/api/projects", body)
            .await
            .status(),
        StatusCode::CREATED
    );
    assert!(path.is_dir());
    assert_eq!(app.projects().await.len(), 2);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn projects_are_loaded_only_when_explicitly_requested() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path());
    let router = router(app.clone());
    let projects =
        json(request(&router, "GET", "/api/projects", serde_json::Value::Null).await).await;
    assert!(projects.as_array().unwrap().is_empty());
    let projects = json(
        request(
            &router,
            "GET",
            &project_uri(directory.path()),
            serde_json::Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(projects.as_array().unwrap().len(), 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn resume_reports_another_writer_as_conflict_instead_of_server_error() {
    let directory = tempfile::tempdir().unwrap();
    let owner = embedded(directory.path());
    let session = owner.new_session(&owner.projects().await[0]).await.unwrap();
    session.submit("seed").await.unwrap().wait().await.unwrap();
    let app = embedded(directory.path());
    let response = request(
        &router(app.clone()),
        "POST",
        &format!("/api/sessions/{}/resume", session.id()),
        serde_json::json!({ "directory": directory.path() }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(json(response).await["error"]
        .as_str()
        .unwrap()
        .contains("另一个 Ash 进程"));
    app.shutdown().await.unwrap();
    owner.shutdown().await.unwrap();
}

/// A real HTTP/runtime fixture for browser tests; no provider credentials or external calls.
#[tokio::test]
#[ignore = "manual browser fixture: cargo test -p ash-web serves_browser_fixture -- --ignored --nocapture"]
async fn serves_browser_fixture() {
    let directory = tempfile::tempdir().unwrap();
    let (app, control) = embedded_with_control(directory.path());
    let root = app.new_session(&app.projects().await[0]).await.unwrap();
    root.submit("browser fixture history")
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let child = control
        .create(
            ash_core::ToolContext {
                identity: root.identity(),
                cancellation: CancellationToken::new(),
                deadline: None,
            },
            ash_collab::AgentArgs {
                profile: "default".into(),
                prompt: None,
            },
        )
        .await
        .unwrap();
    control
        .child_session(root.identity(), child.info.id)
        .unwrap()
        .submit("hold")
        .await
        .unwrap();
    let scroll = app.new_session(&app.projects().await[0]).await.unwrap();
    for index in 0..65 {
        scroll
            .submit(format!("scroll fixture {index}"))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
    }
    for index in 0..24 {
        let sidebar = app.new_session(&app.projects().await[0]).await.unwrap();
        sidebar
            .submit(format!("sidebar fixture {index}"))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
    }
    let owner = embedded(directory.path());
    let locked = owner.new_session(&owner.projects().await[0]).await.unwrap();
    locked
        .submit("locked fixture")
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    std::fs::create_dir(directory.path().join("browser-added-project")).unwrap();
    println!("Browser fixture project: {}", directory.path().display());
    let fixture_address =
        std::env::var("ASH_WEB_FIXTURE_ADDR").unwrap_or_else(|_| "127.0.0.1:8092".into());
    let listener = TcpListener::bind(fixture_address).await.unwrap();
    println!("Browser fixture: http://{}", listener.local_addr().unwrap());
    axum::serve(listener, router(app.clone())).await.unwrap();
    owner.shutdown().await.unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_selection_persists_without_creating_draft_sessions() {
    let data = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join("model.yaml"), "providers:\n  test:\n    api_key: fixture-key\n    models:\n      first: {protocol: openai, context_window: 8192}\n      second: {protocol: openai, context_window: 16384}\n").unwrap();
    let app = Arc::new(
        App::load(ash_app::AppConfig {
            data_dir: data.path().into(),
            ..Default::default()
        })
        .await
        .unwrap(),
    );
    let project = app.create_project(work.path().into(), None).await.unwrap();
    let api = router(app.clone());
    let choices = json(request(&api, "GET", "/api/models", serde_json::Value::Null).await).await;
    assert_eq!(choices["current"], "test/first");
    assert_eq!(choices["choices"].as_array().unwrap().len(), 2);
    assert_eq!(choices["choices"][0]["name"], "first");
    assert_eq!(choices["choices"][0]["provider"], "test");
    let response = request(
        &api,
        "POST",
        "/api/models",
        serde_json::json!({ "model": "test/second" }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(app.active_sessions(&project).is_empty());
    assert!(app.list_sessions(&project, None).await.unwrap().is_empty());
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(data.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(saved["model"], "test/second");
    assert_eq!(saved["recent_models"][0], "test/second");
    let session = app.new_session(&project).await.unwrap();
    assert_eq!(
        session.configuration().await.unwrap().model.as_str(),
        "test/second"
    );
    let uri = format!("/api/sessions/{}/model", session.id());
    let response = request(
        &api,
        "POST",
        &uri,
        serde_json::json!({ "model": "test/first" }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        json(request(&api, "GET", &uri, serde_json::Value::Null).await).await["current"],
        "test/first"
    );
    assert_eq!(
        session.configuration().await.unwrap().max_context_tokens,
        8192
    );
    let response = request(
        &api,
        "POST",
        &uri,
        serde_json::json!({ "model": "test/missing" }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(app.current_model(), "test/first");
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(data.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(saved["model"], "test/first");
    assert_eq!(
        saved["recent_models"],
        serde_json::json!(["test/first", "test/second"])
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_switch_rejects_running_sessions_without_changing_defaults() {
    let directory = tempfile::tempdir().unwrap();
    let app = embedded(directory.path());
    let session = app.new_session(&app.projects().await[0]).await.unwrap();
    session.submit("hold").await.unwrap();
    let response = request(
        &router(app.clone()),
        "POST",
        &format!("/api/sessions/{}/model", session.id()),
        serde_json::json!({ "model": "other" }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(app.current_model(), "test");
    session.cancel_current().await.unwrap();
    app.shutdown().await.unwrap();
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
    let configuration = serde_json::json!({"providers":{"test":{"api_key":null,"base_url":"http://localhost:1234","models":{"model":{"protocol":"openai-responses","context_window":16000,"options":{"reasoning":{"effort":"high"}}}}}}});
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
    let before = std::fs::read(data.path().join("model.yaml")).unwrap();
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
    let restarted = App::load(ash_app::AppConfig {
        data_dir: data.path().into(),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(
        restarted
            .catalog()
            .resolve("test/model")
            .unwrap()
            .context_window,
        16000
    );
}

#[tokio::test]
async fn extension_settings_persist_and_reject_invalid_server_names() {
    let data = tempfile::tempdir().unwrap();
    let app = settings_app(data.path()).await;
    let routes = router(app.clone());
    let configuration = serde_json::json!({"mcp_servers":[{"name":"offline","command":"unused","args":[],"env":{"TEST":"value"},"enabled":false}],"disabled_skills":["fixture-skill"]});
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
                    Json(serde_json::json!({"data":[{"id":"z"},{"id":"a"},{"id":"a"}]}))
                }),
            ),
        )
        .await
        .unwrap();
    });
    let response = request(&router(app), "POST", "/api/settings/models/discover", serde_json::json!({"provider":"test","base_url":format!("http://{address}"),"api_key":null,"protocol":"openai"})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let value: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(value, serde_json::json!([{"id":"a"},{"id":"z"}]));
    server.abort();
}
