use super::*;
use anyhow::{ensure, Context};
use ash_core::{ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, StopReason};
use std::{
    path::Path,
    process::Stdio,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{process::Command, sync::Notify, time::timeout};

struct HeldBotModel {
    release: Arc<Notify>,
    calls: Arc<AtomicUsize>,
}

impl ModelClient for HeldBotModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let input = request
            .context
            .current()
            .map(|(input, _)| input.text())
            .unwrap_or_default();
        if input != "cross-window run" {
            return Err(ProtocolError::InvalidRequest(format!(
                "unexpected Bot input: {input}"
            )));
        }
        let release = self.release.clone();
        Ok(Box::pin(
            futures::stream::once(async move {
                release.notified().await;
                Ok(ModelEvent::Text("cross-window reply".into()))
            })
            .chain(futures::stream::once(async {
                Ok(ModelEvent::Stop(StopReason::EndTurn))
            })),
        ))
    }
}

#[tokio::test]
#[ignore = "requires cached Node, Vite/Solid dependencies, and Playwright Chromium"]
async fn chromium_observes_bot_catalog_changes_in_another_window() -> anyhow::Result<()> {
    let dist = tempfile::tempdir()?;
    let web = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web");
    let build = Command::new(web.join("node_modules/.bin/vp"))
        .current_dir(&web)
        .args(["build", "--logLevel", "error", "--out-dir"])
        .arg(dist.path())
        .kill_on_drop(true)
        .status();
    ensure!(
        timeout(Duration::from_secs(60), build).await??.success(),
        "browser build failed"
    );

    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let (app, _) = App::session_fixture(Arc::new(HeldBotModel {
        release: release.clone(),
        calls: calls.clone(),
    }))
    .await?;
    let app = Arc::new(app);
    let shutdown = CancellationToken::new();
    let routes = model_router(app.clone(), dist.path(), shutdown.clone())?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, routes).await });
    let browser = Command::new("node")
        .current_dir(web)
        .arg("test-fixtures/bot-backend.js")
        .arg(format!("http://{address}"))
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .status();
    let run = timeout(Duration::from_secs(60), browser).await;
    release.notify_one();
    shutdown.cancel();
    server.abort();
    let stopped = timeout(Duration::from_secs(5), app.shutdown()).await;
    let status = run.context("Bot browser timed out")??;
    ensure!(status.success(), "Bot browser fixture failed");
    ensure!(
        calls.load(Ordering::SeqCst) == 1,
        "the second window must observe one real Bot execution"
    );
    stopped??;
    Ok(())
}
