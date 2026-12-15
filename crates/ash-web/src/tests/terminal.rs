use super::*;
use anyhow::{ensure, Context};
use tokio::{process::Command, time::timeout};

#[tokio::test]
#[ignore = "requires Playwright Chromium and ASH_PROJECT_TERMINAL_SHELL=/bin/sh ENV= for a private shell"]
async fn chromium_uses_real_flat_pty_and_observes_archive_from_another_window() -> anyhow::Result<()>
{
    ensure!(
        std::env::var("ASH_PROJECT_TERMINAL_SHELL").as_deref() == Ok("/bin/sh")
            && std::env::var_os("ENV").is_none_or(|value| value.is_empty()),
        "run with ASH_PROJECT_TERMINAL_SHELL=/bin/sh ENV="
    );
    let dist = tempfile::tempdir()?;
    let directory = tempfile::tempdir()?;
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
    let (app, _) = App::session_fixture(Arc::new(TestModel)).await?;
    let app = Arc::new(app);
    let project = app.create_project(directory.path().into(), None).await?;
    let id = ash_core::SessionId::new();
    app.create_session(id, project.id, None).await?;
    let archived = ash_core::SessionId::new();
    app.create_session(archived, project.id, None).await?;
    let shutdown = CancellationToken::new();
    let routes =
        authenticated_model_router(app.clone(), dist.path(), shutdown.clone(), |headers| {
            headers
                .get(header::COOKIE)
                .is_some_and(|value| value == "terminal_fixture=authorized")
        })?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, routes).await });
    let browser = Command::new("node")
        .current_dir(web)
        .arg("test-fixtures/terminal-backend.js")
        .arg(format!("http://{address}"))
        .arg(id.to_string())
        .arg(archived.to_string())
        .kill_on_drop(true)
        .status();
    let run = timeout(Duration::from_secs(60), browser).await;
    let terminals = app.terminals(project.id).await;
    shutdown.cancel();
    server.abort();
    let stopped = timeout(Duration::from_secs(5), app.shutdown()).await;
    ensure!(
        run.context("terminal browser timed out")??.success(),
        "terminal browser failed"
    );
    ensure!(
        terminals?.is_empty(),
        "the fixture terminal outlived its shell"
    );
    stopped??;
    Ok(())
}
