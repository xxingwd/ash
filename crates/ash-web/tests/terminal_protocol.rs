#![cfg(unix)]
//! Explicit real-tmux integration check for the terminal WebSocket protocol.
//!
//! This test is ignored by default because it requires an external tmux binary.
//! It always uses the App's data-directory-derived private socket, never the
//! user's default tmux socket, and its RAII cleanup only kills that socket.
use ash_app::{App, AppConfig, Models};
use ash_core::TerminalId;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    path::Path,
    process::{Command, Output},
    sync::Arc,
    time::Duration,
};
use tokio::net::TcpListener;
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

const GUARD: Duration = Duration::from_secs(5);
type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

struct ServerCleanup(String);
impl Drop for ServerCleanup {
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .args(["-L", &self.0, "kill-server"])
            .env_remove("TMUX")
            .env_remove("TMUX_TMPDIR")
            .output();
    }
}

fn tmux(socket: &str, args: &[&str]) -> Output {
    let output = Command::new("tmux")
        .args(["-u", "-L", socket, "-f", "/dev/null"])
        .args(args)
        .env_remove("TMUX")
        .env_remove("TMUX_TMPDIR")
        .output()
        .expect("run tmux");
    assert!(
        output.status.success(),
        "tmux {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn tmux_text(socket: &str, args: &[&str]) -> String {
    String::from_utf8(tmux(socket, args).stdout)
        .unwrap()
        .trim()
        .into()
}

fn pane_pid(socket: &str, session: &str) -> String {
    tmux_text(
        socket,
        &[
            "display-message",
            "-p",
            "-t",
            &format!("={session}:0.0"),
            "#{pane_pid}",
        ],
    )
}

async fn next_frame(socket: &mut Socket, output: &mut Vec<u8>) -> Option<String> {
    loop {
        let message = socket
            .next()
            .await
            .expect("terminal socket ended")
            .expect("terminal socket error");
        match message {
            Message::Binary(bytes) => {
                output.extend_from_slice(&bytes);
                let ack = json!({"type": "ack", "bytes": bytes.len()});
                socket
                    .send(Message::Text(ack.to_string().into()))
                    .await
                    .unwrap();
                return None;
            }
            Message::Text(text) => return Some(text.to_string()),
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Close(frame) => panic!("terminal closed: {frame:?}"),
            Message::Frame(_) => unreachable!(),
        }
    }
}

async fn wait_event(socket: &mut Socket, output: &mut Vec<u8>, expected: &str) {
    let deadline = tokio::time::Instant::now() + GUARD;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for {expected}");
        let Some(text) = tokio::time::timeout(remaining, next_frame(socket, output))
            .await
            .expect("timed out waiting for a terminal event")
        else {
            continue;
        };
        let value: Value = serde_json::from_str(&text).unwrap();
        match value["type"].as_str() {
            Some("error") => panic!("terminal error: {value}"),
            Some("detached") => panic!("terminal detached before {expected}"),
            Some(kind) if kind == expected => return,
            _ => {}
        }
    }
}

async fn wait_output(socket: &mut Socket, output: &mut Vec<u8>, expected: &str) {
    let deadline = tokio::time::Instant::now() + GUARD;
    loop {
        if String::from_utf8_lossy(output).contains(expected) {
            return;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for {expected:?}; output tail: {:?}",
            String::from_utf8_lossy(&output[output.len().saturating_sub(512)..])
        );
        if let Some(text) = tokio::time::timeout(remaining, next_frame(socket, output))
            .await
            .expect("timed out waiting for terminal output")
        {
            let value: Value = serde_json::from_str(&text).unwrap();
            panic!("terminal control before {expected:?}: {value}");
        }
    }
}

async fn wait_file(path: &Path, expected: &str) {
    let deadline = tokio::time::Instant::now() + GUARD;
    loop {
        if tokio::fs::read_to_string(path).await.ok().as_deref() == Some(expected) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for marker file {path:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_clients(socket: &str, expected: usize) {
    let deadline = tokio::time::Instant::now() + GUARD;
    loop {
        let clients = tmux_text(socket, &["list-clients", "-F", "#{client_pid}"]);
        let count = clients.lines().filter(|line| !line.is_empty()).count();
        if count == expected {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {expected} tmux clients; have {count}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn resize(socket: &mut Socket) {
    socket
        .send(Message::Text(
            json!({"type": "resize", "cols": 100, "rows": 30})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
}

async fn send_command(socket: &mut Socket, command: &str) {
    socket
        .send(Message::Binary(command.as_bytes().to_vec().into()))
        .await
        .unwrap();
}

async fn wait_ready(socket: &mut Socket, output: &mut Vec<u8>) {
    resize(socket).await;
    wait_event(socket, output, "ready").await;
}

async fn open_app(directory: &Path) -> Arc<App> {
    let models = Models::from_config(
        serde_json::from_value(json!({
            "providers": {"fixture": {"models": {"test": {"protocol": "openai", "context_window": 131072}}}}
        }))
        .unwrap(),
    )
    .unwrap();
    Arc::new(
        App::open(
            AppConfig {
                data_dir: directory.join("data"),
                ..Default::default()
            },
            Arc::new(models),
        )
        .await
        .unwrap(),
    )
}

#[tokio::test]
#[ignore = "requires tmux; run explicitly with --ignored"]
async fn ready_ack_reattach_and_explicit_stop_use_one_isolated_shell() {
    // A dedicated test process starts its own tmux server; keep its shell free of
    // the invoking user's startup files.
    std::env::set_var("SHELL", "/bin/sh");
    std::env::set_var("ENV", "/dev/null");
    std::env::set_var("BASH_ENV", "/dev/null");

    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let app = open_app(directory.path()).await;
    let project = app
        .create_project(workspace, Some("terminal protocol".into()))
        .await
        .unwrap();
    let id = TerminalId::new();
    assert_eq!(app.create_terminal(project.id, id).await.unwrap().id, id);
    let target = app.attach_terminal(project.id, id).await.unwrap();
    let _cleanup = ServerCleanup(target.socket_name.clone());
    tmux(
        &target.socket_name,
        &["set-option", "-g", "default-shell", "/bin/sh"],
    );
    tmux(
        &target.socket_name,
        &["set-option", "-g", "default-command", "/bin/sh"],
    );
    tmux(
        &target.socket_name,
        &[
            "respawn-pane",
            "-k",
            "-t",
            &format!("={}:0.0", target.session),
        ],
    );
    let pid = pane_pid(&target.socket_name, &target.session);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let served = tokio::spawn({
        let app = app.clone();
        async move {
            axum::serve(listener, ash_web::router(app)).await.unwrap();
        }
    });
    let url = format!(
        "ws://{address}/api/workspace/terminal?project_id={}&terminal_id={id}",
        project.id
    );
    let (mut socket, _) = connect_async(&url).await.unwrap();
    let mut output = Vec::new();
    wait_ready(&mut socket, &mut output).await;

    let token = format!("terminal-{id}");
    let marker = directory.path().join("terminal-marker");
    // More than the 64 KiB ACK window forces real output backpressure to drain.
    let command = format!(
        "ASH_T_TOKEN={token}; export ASH_T_TOKEN; seq 1 20000; printf 'MARKER=%s\\n' \"$ASH_T_TOKEN\"; printf '%s' \"$ASH_T_TOKEN\" > '{}'\n",
        marker.display()
    );
    send_command(&mut socket, &command).await;
    wait_output(&mut socket, &mut output, &format!("MARKER={token}")).await;
    wait_file(&marker, &token).await;

    socket.close(None).await.unwrap();
    drop(socket);
    wait_clients(&target.socket_name, 0).await;
    let terminals = app.terminals(project.id).await.unwrap();
    assert_eq!(terminals.len(), 1);
    assert_eq!(terminals[0].id, id);

    let (mut socket, _) = connect_async(&url).await.unwrap();
    let mut output = Vec::new();
    wait_ready(&mut socket, &mut output).await;
    assert_eq!(pane_pid(&target.socket_name, &target.session), pid);
    send_command(&mut socket, "printf 'PERSIST=%s\\n' \"$ASH_T_TOKEN\"\n").await;
    wait_output(&mut socket, &mut output, &format!("PERSIST={token}")).await;
    assert_eq!(app.terminals(project.id).await.unwrap().len(), 1);

    socket.close(None).await.unwrap();
    drop(socket);
    app.stop_terminal(project.id, id).await.unwrap();
    assert!(app.terminals(project.id).await.unwrap().is_empty());
    app.shutdown().await.unwrap();
    served.abort();
}
