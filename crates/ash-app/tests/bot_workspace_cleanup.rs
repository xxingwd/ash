//! Public App lifecycle followed by explicit offline, empty-only reclamation.
#![cfg(unix)]

use ash_app::{App, AppConfig, BotConfiguration, CreateBot, Models};
use ash_core::{
    AppError, AshError, ItemId, ModelClient, ModelEvent, ModelRequest, ModelStream, ProjectId,
    ProtocolError, SessionId, StopReason, TerminalId,
};
use std::{
    path::Path,
    process::Output,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

#[derive(Default)]
struct Model(AtomicUsize);
impl ModelClient for Model {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("business history remains intact".into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

async fn open(data: &Path, model: Arc<Model>) -> App {
    let models = Models::from_config(serde_json::from_value(serde_json::json!({
        "providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}
    })).unwrap()).unwrap().with_client("fixture/model", model).unwrap();
    App::open(
        AppConfig {
            data_dir: data.into(),
            ..Default::default()
        },
        Arc::new(models),
    )
    .await
    .unwrap()
}

fn cleanup_command(data: &Path, project: ProjectId, apply: bool) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("python3");
    command
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/cleanup-bot-workspace.py"))
        .arg("--data-dir")
        .arg(data)
        .arg("--project-id")
        .arg(project.to_string());
    if apply {
        command.arg("--apply");
    }
    command
}

async fn output(mut command: tokio::process::Command) -> Output {
    command.kill_on_drop(true);
    tokio::time::timeout(std::time::Duration::from_secs(10), command.output())
        .await
        .unwrap()
        .unwrap()
}

fn private_socket(data: &Path) -> String {
    let canonical = std::fs::canonicalize(data).unwrap();
    format!(
        "ash-{}",
        uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_URL,
            canonical.as_os_str().as_encoded_bytes()
        )
    )
}

async fn cleanup(data: &Path, project: ProjectId, apply: bool) -> Output {
    use std::os::unix::fs::PermissionsExt;
    // A subprocess-only boundary fixture: default tests require no tmux binary
    // or server. Check the private-socket query before returning standard no-server.
    let binaries = tempfile::tempdir().unwrap();
    let tmux = binaries.path().join("tmux");
    std::fs::write(&tmux, r#"#!/bin/sh
if [ "$#" -ne 8 ] || [ "$1" != '-u' ] || [ "$2" != '-L' ] || [ "$3" != "$ASH_CLEANUP_EXPECTED_SOCKET" ] || [ "$4" != '-f' ] || [ "$5" != '/dev/null' ] || [ "$6" != 'list-sessions' ] || [ "$7" != '-F' ] || [ "$8" != '#{session_name}' ]; then
    printf '%s\n' 'unexpected tmux operation or socket' >&2
    exit 2
fi
printf '%s\n' 'no server running on cleanup-boundary-fixture' >&2
exit 1
"#).unwrap();
    std::fs::set_permissions(tmux, std::fs::Permissions::from_mode(0o700)).unwrap();
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(binaries.path().to_path_buf()).chain(std::env::split_paths(&inherited)),
    )
    .unwrap();
    let mut command = cleanup_command(data, project, apply);
    command
        .env("PATH", path)
        .env("ASH_CLEANUP_EXPECTED_SOCKET", private_socket(data));
    output(command).await
}

fn assert_success(output: Output) {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn backups(data: &Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(data)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "bak"))
        .collect()
}

#[tokio::test]
async fn retired_bot_workspace_reclamation_waits_for_copies_and_preserves_other_app_facts() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let business = temp.path().join("business");
    std::fs::create_dir(&business).unwrap();
    std::fs::write(business.join("keep.txt"), "business user files").unwrap();
    let model = Arc::new(Model::default());
    let app = open(&data, model.clone()).await;
    let project = app
        .create_project(business.clone(), Some("Business".into()))
        .await
        .unwrap();
    let unrelated = SessionId::new();
    app.create_session(unrelated, project.id, None, None)
        .await
        .unwrap();
    let branch = app
        .session(unrelated)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    app.followup(branch, ItemId::new(), "preserve this history".into(), None)
        .await
        .unwrap();
    app.drain(unrelated).await.unwrap();
    let history = serde_json::to_value(app.export_history(unrelated).await.unwrap()).unwrap();
    let unrelated_before = app.session(unrelated).await.unwrap().session;
    let request = CreateBot {
        id: SessionId::new(),
        config: BotConfiguration {
            name: "Retirable assistant".into(),
            model: None,
            profile: ash_app::BotProfile::builtin().unwrap(),
            allowed_projects: vec![],
            enabled: false,
        },
    };
    let bot = app.create_bot(request.clone()).await.unwrap();
    assert_eq!(bot.workspace.id.to_string(), request.id.to_string());
    let copy = SessionId::new();
    app.copy_session(request.id, copy).await.unwrap();
    assert_eq!(app.workspace(copy).await.unwrap(), bot.workspace);
    // Even a valid empty resource cannot be reclaimed while the host owns ash.lock.
    let locked = cleanup(&data, bot.workspace.id, true).await;
    assert!(!locked.status.success());
    assert!(String::from_utf8_lossy(&locked.stderr).contains("Ash is running"));
    assert!(backups(&data).is_empty());
    app.delete_bot(request.id, bot.session.session.revision)
        .await
        .unwrap();
    assert!(bot.workspace.directory.is_dir());
    app.shutdown().await.unwrap();

    // The default boundary fixture proves only the private-socket inspection
    // contract; the opt-in test below exercises the real terminal lifecycle.
    let referenced = cleanup(&data, bot.workspace.id, true).await;
    assert!(!referenced.status.success());
    assert!(String::from_utf8_lossy(&referenced.stderr).contains("referenced"));
    assert!(backups(&data).is_empty());
    let app = open(&data, model.clone()).await;
    assert_eq!(app.workspace(copy).await.unwrap(), bot.workspace);
    assert_eq!(
        app.session(unrelated).await.unwrap().session,
        unrelated_before
    );
    assert_eq!(
        serde_json::to_value(app.export_history(unrelated).await.unwrap()).unwrap(),
        history
    );
    let revision = app.session(copy).await.unwrap().session.revision;
    app.delete_session(copy, revision).await.unwrap();
    app.shutdown().await.unwrap();

    assert_success(cleanup(&data, bot.workspace.id, false).await);
    assert!(bot.workspace.directory.is_dir());
    assert!(backups(&data).is_empty());
    assert_success(cleanup(&data, bot.workspace.id, true).await);
    assert!(!bot.workspace.directory.exists());
    assert!(bot.workspace.directory.parent().unwrap().is_dir());
    let saved = backups(&data);
    assert_eq!(saved.len(), 1);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&saved[0]).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_success(cleanup(&data, bot.workspace.id, true).await);
    assert_eq!(backups(&data), saved);

    let app = open(&data, model.clone()).await;
    assert!(matches!(
        app.update_project(bot.workspace.id, None, false).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert_eq!(app.projects().await.unwrap(), vec![project]);
    assert_eq!(
        app.session(unrelated).await.unwrap().session,
        unrelated_before
    );
    assert_eq!(
        serde_json::to_value(app.export_history(unrelated).await.unwrap()).unwrap(),
        history
    );
    assert!(app.bots().await.unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(business.join("keep.txt")).unwrap(),
        "business user files"
    );
    assert_eq!(
        model.0.load(Ordering::SeqCst),
        1,
        "neither reopen nor cleanup authorizes work"
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "requires tmux; run explicitly with --ignored"]
async fn real_private_terminal_blocks_retired_workspace_cleanup_until_explicitly_stopped() {
    struct PrivateTerminal {
        socket: String,
        session: String,
    }
    impl PrivateTerminal {
        fn command(&self, arguments: &[&str]) -> tokio::process::Command {
            let mut command = tokio::process::Command::new("tmux");
            command
                .args(["-u", "-L", &self.socket, "-f", "/dev/null"])
                .args(arguments)
                .env_remove("TMUX")
                .env_remove("TMUX_TMPDIR");
            command
        }
        async fn fact(&self, format: &str) -> Vec<u8> {
            let result =
                output(self.command(&["display-message", "-p", "-t", &self.session, format])).await;
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            result.stdout
        }
    }
    impl Drop for PrivateTerminal {
        fn drop(&mut self) {
            // Panic cleanup targets only the one session created by this test.
            let _ = std::process::Command::new("tmux")
                .args([
                    "-u",
                    "-L",
                    &self.socket,
                    "-f",
                    "/dev/null",
                    "kill-session",
                    "-t",
                    &self.session,
                ])
                .env_remove("TMUX")
                .env_remove("TMUX_TMPDIR")
                .output();
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let model = Arc::new(Model::default());
    let app = open(&data, model.clone()).await;
    let id = SessionId::new();
    let bot = app
        .create_bot(CreateBot {
            id,
            config: BotConfiguration {
                name: "Terminal owner".into(),
                model: None,
                profile: ash_app::BotProfile::builtin().unwrap(),
                allowed_projects: vec![],
                enabled: false,
            },
        })
        .await
        .unwrap();
    let copy = SessionId::new();
    app.copy_session(id, copy).await.unwrap();
    let terminal_id = TerminalId::new();
    let terminal = PrivateTerminal {
        socket: private_socket(&data),
        session: format!("{}_{terminal_id}", bot.workspace.id),
    };
    // Real private tmux identity, but a controlled direct-exec process rather
    // than App.create_terminal's interactive user shell. No rc/history is involved.
    assert_success(
        output(terminal.command(&[
            "new-session",
            "-d",
            "-s",
            &terminal.session,
            "-c",
            bot.workspace.directory.to_str().unwrap(),
            "--",
            "/bin/sleep",
            "60",
        ]))
        .await,
    );
    assert_success(
        output(terminal.command(&[
            "set-option",
            "-t",
            &terminal.session,
            "@cleanup_evidence",
            "retained",
        ]))
        .await,
    );
    let pid = terminal.fact("#{pane_pid}").await;
    let marker = terminal.fact("#{@cleanup_evidence}").await;
    assert_eq!(marker, b"retained\n");
    assert!(String::from_utf8_lossy(&pid).trim().parse::<u32>().is_ok());
    app.delete_bot(id, bot.session.session.revision)
        .await
        .unwrap();
    let revision = app.session(copy).await.unwrap().session.revision;
    app.delete_session(copy, revision).await.unwrap();
    app.shutdown().await.unwrap();

    let refused = output(cleanup_command(&data, bot.workspace.id, true)).await;
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("live terminals"));
    assert!(bot.workspace.directory.is_dir());
    assert!(backups(&data).is_empty());
    {
        let database = rusqlite::Connection::open(data.join("ash.sqlite3")).unwrap();
        assert_eq!(
            database
                .query_row(
                    "SELECT bot_id FROM bot_workspaces WHERE project_id=?1",
                    [bot.workspace.id.to_string()],
                    |row| row.get::<_, Option<String>>(0)
                )
                .unwrap(),
            None
        );
        assert_eq!(
            database
                .query_row(
                    "SELECT directory FROM projects WHERE id=?1",
                    [bot.workspace.id.to_string()],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            bot.workspace.directory.to_str().unwrap()
        );
    }
    assert_eq!(terminal.fact("#{pane_pid}").await, pid);
    assert_eq!(terminal.fact("#{@cleanup_evidence}").await, marker);
    assert_success(output(terminal.command(&["kill-session", "-t", &terminal.session])).await);
    assert_success(output(cleanup_command(&data, bot.workspace.id, true)).await);
    assert!(!bot.workspace.directory.exists());
    let app = open(&data, model.clone()).await;
    assert!(matches!(
        app.update_project(bot.workspace.id, None, false).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert_eq!(model.0.load(Ordering::SeqCst), 0);
    app.shutdown().await.unwrap();
}
