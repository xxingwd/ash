use super::*;
use crate::{router_with_state, App};
use axum::{body::to_bytes, http::Request};
use futures::StreamExt;
use std::{
    io,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    task::{Context, Poll},
};
use tokio::{io::ReadBuf, sync::Notify};
use tower::ServiceExt;

struct Fixture {
    directory: tempfile::TempDir,
    state: WebState,
}
impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let models = ash_app::Models::from_config(
            serde_json::from_value(serde_json::json!({
                "providers": {"fixture": {"models": {"model": {"protocol": "openai"}}}}
            }))
            .unwrap(),
        )
        .unwrap();
        let app = Arc::new(
            App::open(
                ash_app::AppConfig {
                    data_dir: directory.path().join("data"),
                    ..Default::default()
                },
                Arc::new(models),
            )
            .await
            .unwrap(),
        );
        app.create_project(directory.path().into(), None)
            .await
            .unwrap();
        Self {
            directory,
            state: WebState::new(app, CancellationToken::new()),
        }
    }
    async fn get(&self, path: impl AsRef<Path>, download: bool) -> Response {
        let mut url = reqwest::Url::parse("http://localhost/api/workspace/file").unwrap();
        url.query_pairs_mut()
            .append_pair("directory", &self.directory.path().to_string_lossy())
            .append_pair("path", &path.as_ref().to_string_lossy());
        if download {
            url.query_pairs_mut().append_pair("download", "1");
        }
        router_with_state(self.state.clone())
            .oneshot(
                Request::builder()
                    .uri(url.as_str())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }
    fn write(&self, name: &str, bytes: &[u8]) {
        std::fs::write(self.directory.path().join(name), bytes).unwrap();
    }
    async fn close(self) {
        self.state.app.shutdown().await.unwrap();
    }
}
async fn bytes(response: Response) -> Bytes {
    to_bytes(response.into_body(), usize::MAX).await.unwrap()
}

#[tokio::test]
async fn file_returns_original_text_binary_and_empty_bytes_with_exact_headers() {
    let fixture = Fixture::new().await;
    for (name, content, mime) in [
        (
            "source.rs",
            &b"fn main() {}\n"[..],
            "text/plain; charset=utf-8",
        ),
        ("binary", &b"\0\xff"[..], "application/octet-stream"),
        ("empty", &b""[..], "text/plain; charset=utf-8"),
    ] {
        fixture.write(name, content);
        for download in [false, true] {
            let response = fixture.get(name, download).await;
            assert_eq!(response.status(), 200);
            assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
            assert_eq!(
                response.headers()[header::CONTENT_LENGTH],
                content.len().to_string()
            );
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            assert_eq!(
                response.headers()[header::X_CONTENT_TYPE_OPTIONS],
                "nosniff"
            );
            assert_eq!(bytes(response).await, content);
        }
    }
    assert!(fixture
        .state
        .app
        .open_catalog()
        .await
        .unwrap()
        .snapshot()
        .sessions
        .is_empty());
    fixture.close().await;
}

#[tokio::test]
async fn file_sandboxes_active_content_and_keeps_native_image_bytes() {
    let fixture = Fixture::new().await;
    for (name, content, mime) in [
        (
            "page.html",
            &b"<script>parent.document.body.remove()</script>"[..],
            "text/html; charset=utf-8",
        ),
        (
            "icon.svg",
            &b"<svg onload='alert(1)'/>"[..],
            "image/svg+xml",
        ),
        ("picture", &b"\x89PNG\r\n\x1a\nraw"[..], "image/png"),
        ("photo", &b"\xff\xd8\xffraw"[..], "image/jpeg"),
        ("animated", &b"GIF89araw"[..], "image/gif"),
        ("webp", &b"RIFFxxxxWEBPraw"[..], "image/webp"),
        (
            "code.js",
            &b"alert(1)"[..],
            "text/javascript; charset=utf-8",
        ),
        ("style.css", &b"body{}"[..], "text/css; charset=utf-8"),
        ("data.json", &b"{}"[..], "application/json"),
    ] {
        fixture.write(name, content);
        let response = fixture.get(name, false).await;
        assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
        let csp = response.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert!(csp.starts_with("sandbox allow-scripts;"));
        assert!(!csp.contains("allow-same-origin"));
        assert_eq!(
            response.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );
        assert_eq!(bytes(response).await, content);
    }
    fixture.close().await;
}

#[tokio::test]
async fn attachment_encodes_utf8_spaces_percent_and_quotes_without_header_injection() {
    let fixture = Fixture::new().await;
    let name = "中文 a%\"\r\n.txt";
    fixture.write(name, b"content");
    let response = fixture.get(name, true).await;
    let disposition = response.headers()[header::CONTENT_DISPOSITION]
        .to_str()
        .unwrap();
    assert_eq!(
        disposition,
        "attachment; filename=\"__ a%___.txt\"; filename*=UTF-8''%E4%B8%AD%E6%96%87%20a%25___.txt"
    );
    assert!(!disposition.contains(['\r', '\n']));
    assert_eq!(bytes(response).await, "content");
    let response = fixture.get(name, false).await;
    assert!(response.headers()[header::CONTENT_DISPOSITION]
        .to_str()
        .unwrap()
        .starts_with("inline;"));
    assert_eq!(bytes(response).await, "content");
    fixture.close().await;
}

#[tokio::test]
async fn preview_rejects_large_text_and_images_while_download_streams_them_completely() {
    let fixture = Fixture::new().await;
    for name in ["large.txt", "large.png"] {
        let mut content = vec![b'x'; MAX_BYTES + 1];
        if name.ends_with(".png") {
            content[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        }
        fixture.write(name, &content);
        assert_eq!(fixture.get(name, false).await.status(), 413);
        let response = fixture.get(name, true).await;
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.headers()[header::CONTENT_LENGTH],
            content.len().to_string()
        );
        let mut stream = response.into_body().into_data_stream();
        let mut received = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.unwrap();
            assert!(chunk.len() <= 64 * 1024);
            received.extend_from_slice(&chunk);
        }
        assert_eq!(received, content);
    }
    fixture.close().await;
}

#[tokio::test]
async fn registered_directory_does_not_sandbox_absolute_or_parent_paths() {
    let fixture = Fixture::new().await;
    let outside = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(outside.path(), b"outside").unwrap();
    let relative = Path::new("..").join(outside.path().file_name().unwrap());
    for path in [outside.path(), relative.as_path()] {
        for download in [false, true] {
            assert_eq!(bytes(fixture.get(path, download).await).await, "outside");
        }
    }
    assert_eq!(fixture.get("data", false).await.status(), 400);
    assert_eq!(fixture.get("missing", true).await.status(), 400);
    // The route still passes through the existing same-origin middleware.
    let response = router_with_state(fixture.state.clone())
        .oneshot(
            Request::builder()
                .uri("/api/workspace/file")
                .header("sec-fetch-site", "cross-site")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    fixture.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn ordinary_symlinks_work_but_fifo_device_and_directory_never_block_open() {
    let fixture = Fixture::new().await;
    let outside = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(outside.path(), b"linked").unwrap();
    std::os::unix::fs::symlink(outside.path(), fixture.directory.path().join("link")).unwrap();
    for download in [false, true] {
        assert_eq!(bytes(fixture.get("link", download).await).await, "linked");
    }
    let fifo = fixture.directory.path().join("fifo");
    assert!(tokio::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .await
        .unwrap()
        .success());
    for path in [
        fifo.as_path(),
        Path::new("/dev/zero"),
        fixture.directory.path(),
    ] {
        for download in [false, true] {
            let response =
                tokio::time::timeout(Duration::from_secs(1), fixture.get(path, download))
                    .await
                    .unwrap();
            assert_eq!(response.status(), 400);
        }
    }
    fixture.close().await;
}

#[tokio::test]
async fn unregistered_directory_is_rejected_and_download_does_not_extend_other_queries() {
    let fixture = Fixture::new().await;
    let unregistered = tempfile::tempdir().unwrap();
    let uri = format!(
        "/api/workspace/file?directory={}&path=file&download=1",
        unregistered.path().display()
    );
    let response = router_with_state(fixture.state.clone())
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), 404);
    for endpoint in ["tree", "git"] {
        let uri = format!(
            "/api/workspace/{endpoint}?directory={}&download=1",
            fixture.directory.path().display()
        );
        let response = router_with_state(fixture.state.clone())
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
    }
    fixture.close().await;
}

#[tokio::test]
async fn opened_download_caps_growth_at_declared_length_and_reports_truncation() {
    let fixture = Fixture::new().await;
    let content = vec![b'x'; 128 * 1024];
    fixture.write("mutable", &content);
    let response = fixture.get("mutable", true).await;
    assert_eq!(
        response.headers()[header::CONTENT_LENGTH],
        content.len().to_string()
    );
    let path = fixture.directory.path().join("mutable");
    let file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    std::io::Write::write_all(&mut &file, b"new bytes after metadata").unwrap();
    assert_eq!(bytes(response).await, content);

    let response = fixture.get("mutable", true).await;
    file.set_len(513).unwrap();
    let error = to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap_err();
    let mut source: &(dyn std::error::Error + 'static) = &error;
    loop {
        if let Some(error) = source.downcast_ref::<std::io::Error>() {
            assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
            break;
        }
        source = source
            .source()
            .expect("download error retains its IO cause");
    }
    fixture.close().await;
}

#[tokio::test]
async fn preview_checks_actual_growth_and_shortening_on_the_opened_handle() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), b"original twelve").unwrap();
    let original_length = file.as_file().metadata().unwrap().len();
    let reader = tokio::fs::File::from_std(file.reopen().unwrap());
    // Change the file only after opening and capturing its real advertised size.
    std::fs::write(file.path(), vec![b'x'; MAX_BYTES + 10]).unwrap();
    assert!(matches!(
        preview_bytes(reader, original_length).await,
        Err(ApiError::PayloadTooLarge(_))
    ));
    std::fs::write(file.path(), b"original twelve").unwrap();
    let original_length = file.as_file().metadata().unwrap().len();
    let reader = tokio::fs::File::from_std(file.reopen().unwrap());
    file.as_file().set_len(5).unwrap();
    assert!(matches!(
        preview_bytes(reader, original_length).await,
        Err(ApiError::Conflict(_))
    ));
}

struct PendingReader {
    polled: Arc<Notify>,
    dropped: Arc<AtomicBool>,
}
impl AsyncRead for PendingReader {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.polled.notify_one();
        Poll::Pending
    }
}
impl Drop for PendingReader {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn shutdown_cancels_pending_stream_io_and_body_drop_releases_the_reader() {
    let cancellation = CancellationToken::new();
    let polled = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let body = Body::from_stream(file_stream(
        PendingReader {
            polled: polled.clone(),
            dropped: dropped.clone(),
        },
        Bytes::new(),
        1,
        cancellation.clone(),
    ));
    let read = tokio::spawn(async move { to_bytes(body, 10).await });
    polled.notified().await;
    cancellation.cancel();
    assert!(read.await.unwrap().is_err());
    assert!(dropped.load(Ordering::SeqCst));

    dropped.store(false, Ordering::SeqCst);
    let body = Body::from_stream(file_stream(
        PendingReader {
            polled,
            dropped: dropped.clone(),
        },
        Bytes::new(),
        1,
        CancellationToken::new(),
    ));
    drop(body);
    assert!(dropped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn shutdown_rejects_open_and_interrupts_an_already_returned_download() {
    let fixture = Fixture::new().await;
    fixture.write("file", &vec![b'x'; 1024]);
    let response = fixture.get("file", true).await;
    fixture.state.shutdown.cancel();
    assert!(to_bytes(response.into_body(), usize::MAX).await.is_err());
    assert_eq!(fixture.get("file", true).await.status(), 503);
    fixture.close().await;
}
