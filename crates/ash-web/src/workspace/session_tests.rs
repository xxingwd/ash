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

async fn send(router: &Router, method: &str, uri: &str, authorized: bool, body: Body) -> Response {
    let mut builder = axum::http::Request::builder()
        .uri(uri)
        .method(method)
        .header(header::CONTENT_TYPE, "application/json");
    if authorized {
        builder = builder.header(header::AUTHORIZATION, "Bearer fixture");
    }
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
async fn authenticated_workspace_reads_registered_projects() {
    let data = tempfile::tempdir().unwrap();
    let app = Arc::new(
        ash_app::App::start_flat_preview(
            data.path().join("private-data"),
            "fixture/text".into(),
            Arc::new(NoModel),
            ash_agent::DEFAULT_MAX_CONTEXT_TOKENS,
            Arc::default(),
            false,
        )
        .await
        .unwrap(),
    );
    let directory = tempfile::tempdir().unwrap();
    let project = app
        .create_project(directory.path().into(), Some("read fixture".into()))
        .await
        .unwrap();
    let file = directory.path().join("notes.txt");
    git_fixture(directory.path(), &["init", "--quiet"]);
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
    let dist = tempfile::tempdir().unwrap();
    std::fs::write(dist.path().join("index.html"), "fixture").unwrap();
    let stop = CancellationToken::new();
    let preview = crate::model_router(app.clone(), dist.path(), stop.clone()).unwrap();
    let trusted = crate::authenticated_model_router(app.clone(), dist.path(), stop, |headers| {
        headers
            .get(header::AUTHORIZATION)
            .is_some_and(|value| value == "Bearer fixture")
    })
    .unwrap();
    let route = |name: &str, extra: &str| {
        format!(
            "/api/workspace/{name}?directory={}{extra}",
            project.directory.display()
        )
    };
    for (endpoint, extra) in [
        ("tree", ""),
        ("path", "&path=notes.txt"),
        ("file", "&path=notes.txt"),
        ("git", ""),
        ("git/log", ""),
        ("git/commit", "&hash=aaaa"),
        ("git/diff", "&path=notes.txt"),
    ] {
        let uri = route(endpoint, extra);
        assert_eq!(
            send(&preview, "GET", &uri, false, Body::empty())
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            send(&trusted, "GET", &uri, false, Body::empty())
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let tree =
        read_json(send(&trusted, "GET", &route("tree", ""), true, Body::empty()).await).await;
    assert!(tree["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "notes.txt"));
    let path = read_json(
        send(
            &trusted,
            "GET",
            &route("path", "&path=notes.txt"),
            true,
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(path["directory"], false);
    let download = send(
        &trusted,
        "GET",
        &route("file", "&path=notes.txt&download=1"),
        true,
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
    let status =
        read_json(send(&trusted, "GET", &route("git", ""), true, Body::empty()).await).await;
    assert_eq!(status["files"][0]["path"], "notes.txt");
    let log =
        read_json(send(&trusted, "GET", &route("git/log", ""), true, Body::empty()).await).await;
    let hash = log["commits"][0]["hash"].as_str().unwrap();
    let commit = read_json(
        send(
            &trusted,
            "GET",
            &route("git/commit", &format!("&hash={hash}")),
            true,
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(commit["commit"]["hash"], hash);
    let diff = read_json(
        send(
            &trusted,
            "GET",
            &route("git/diff", "&path=notes.txt"),
            true,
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
    assert_eq!(
        send(&preview, "POST", edit, false, edits()).await.status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        send(&trusted, "POST", edit, false, edits()).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let diff = read_json(send(&trusted, "POST", edit, true, edits()).await).await;
    assert!(diff["diff"].as_str().unwrap().contains("+example"));
    assert_eq!(std::fs::read_to_string(file).unwrap(), "changed\n");
    let outside = format!("/api/workspace/tree?directory={}", dist.path().display());
    assert_eq!(
        send(&trusted, "GET", &outside, true, Body::empty())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    app.shutdown().await.unwrap();
}
