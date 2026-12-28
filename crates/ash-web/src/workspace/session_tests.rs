use super::*;
use ash_core::{ModelClient, ModelRequest, ModelStream, ProtocolError};
use axum::{body::to_bytes, http::StatusCode};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

struct NoModel;
impl ModelClient for NoModel {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        panic!("a read-only workspace must not start a model call")
    }
}

async fn send(router: &Router, method: &str, uri: &str, body: Body) -> Response {
    let builder = axum::http::Request::builder()
        .uri(uri)
        .method(method)
        .header(header::CONTENT_TYPE, "application/json");
    router
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap()
}

async fn read_json(response: Response) -> Value {
    let status = response.status();
    let body = to_bytes(response.into_body(), MAX_BYTES).await.unwrap();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    serde_json::from_slice(&body).unwrap()
}

fn git_fixture(directory: &Path, args: &[&str]) {
    let result = std::process::Command::new("git")
        .current_dir(directory)
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
}

#[tokio::test]
async fn workspace_reads_registered_projects() {
    let (app, _) = ash_app::App::session_fixture(Arc::new(NoModel))
        .await
        .unwrap();
    let app = Arc::new(app);
    let directory = tempfile::tempdir().unwrap();
    let project = app
        .create_project(directory.path().into(), Some("read fixture".into()))
        .await
        .unwrap();
    let file = directory.path().join("notes.txt");
    git_fixture(directory.path(), &["init", "--quiet", "-b", "main"]);
    std::fs::write(&file, "original\n").unwrap();
    git_fixture(directory.path(), &["add", "notes.txt"]);
    git_fixture(
        directory.path(),
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "--message=Initial notes",
        ],
    );
    std::fs::write(&file, "changed\n").unwrap();
    let router = crate::router(app.clone());
    let route = |name: &str, extra: &str| {
        format!(
            "/api/workspace/{name}?directory={}{extra}",
            project.directory.display()
        )
    };
    let tree = read_json(send(&router, "GET", &route("tree", ""), Body::empty()).await).await;
    assert!(tree["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "notes.txt"));
    let path = read_json(
        send(
            &router,
            "GET",
            &route("path", "&path=notes.txt"),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(path["directory"], false);
    let download = send(
        &router,
        "GET",
        &route("file", "&path=notes.txt&download=1"),
        Body::empty(),
    )
    .await;
    assert_eq!(download.status(), StatusCode::OK);
    assert!(download.headers()[header::CONTENT_DISPOSITION]
        .to_str()
        .unwrap()
        .starts_with("attachment;"));
    assert_eq!(
        to_bytes(download.into_body(), 128).await.unwrap(),
        "changed\n"
    );
    let status = read_json(send(&router, "GET", &route("git", ""), Body::empty()).await).await;
    assert_eq!(status["files"][0]["path"], "notes.txt");
    git_fixture(directory.path(), &["branch", "release"]);
    git_fixture(directory.path(), &["tag", "v1"]);
    git_fixture(
        directory.path(),
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    git_fixture(
        directory.path(),
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    let branches =
        read_json(send(&router, "GET", &route("git/branches", ""), Body::empty()).await).await;
    assert_eq!(
        branches,
        json!({
            "current":"refs/heads/main", "dirty":true,
            "branches":["refs/heads/main", "refs/heads/release", "refs/remotes/origin/main"]
        })
    );
    let log = read_json(send(&router, "GET", &route("git/log", ""), Body::empty()).await).await;
    let hash = log["commits"][0]["hash"].as_str().unwrap();
    let commit = read_json(
        send(
            &router,
            "GET",
            &route("git/commit", &format!("&hash={hash}")),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(commit["commit"]["hash"], hash);
    let diff = read_json(
        send(
            &router,
            "GET",
            &route("git/diff", "&path=notes.txt"),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert!(diff["diff"].as_str().unwrap().contains("+changed"));
    let edit = "/api/workspace/edit-diff";
    let edits = || {
        Body::from(json!({"directory": project.directory, "path": "notes.txt", "edits": [{"oldText": "changed\n", "newText": "example\n"}]}).to_string())
    };
    let diff = read_json(send(&router, "POST", edit, edits()).await).await;
    assert!(diff["diff"].as_str().unwrap().contains("+example"));
    assert_eq!(std::fs::read_to_string(file).unwrap(), "changed\n");
    let outside = tempfile::tempdir().unwrap();
    let outside = format!("/api/workspace/tree?directory={}", outside.path().display());
    assert_eq!(
        send(&router, "GET", &outside, Body::empty()).await.status(),
        StatusCode::NOT_FOUND
    );
    app.shutdown().await.unwrap();
}
