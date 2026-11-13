//! Connection-owned tmux attach clients. Shells belong to tmux and survive detach.
use super::{ApiError, WebState};
use ash_app::TerminalAttachment;
use ash_core::{ProjectId, TerminalId};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Query, State,
    },
    response::Response,
};
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, PtySize};
use serde::Deserialize;
use std::io::{Read, Write};
use tokio::sync::mpsc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TerminalRequest {
    project_id: ProjectId,
    terminal_id: TerminalId,
}
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Control {
    Resize { cols: u16, rows: u16 },
}
enum Command {
    Write(Vec<u8>),
    Resize(PtySize),
}
struct ChildGuard(Box<dyn ChildKiller + Send + Sync>);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
    }
}
struct Pty {
    input: mpsc::Sender<Command>,
    output: mpsc::Receiver<Vec<u8>>,
}
impl Pty {
    fn start(target: TerminalAttachment) -> anyhow::Result<Self> {
        let pair = native_pty_system().openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })?;
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;
        let mut command = CommandBuilder::new("tmux");
        command.args([
            "-L",
            &target.socket_name,
            "-f",
            "/dev/null",
            "attach-session",
            "-t",
            &format!("={}", target.session),
        ]);
        command.env_remove("TMUX");
        command.env_remove("TMUX_TMPDIR");
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        // The host may disable log colors; the interactive PTY has its own color support.
        command.env_remove("NO_COLOR");
        let mut child = pair.slave.spawn_command(command)?;
        let guard = ChildGuard(child.clone_killer());
        drop(pair.slave);
        let (input, mut commands) = mpsc::channel(32);
        let (output, received) = mpsc::channel(32);
        std::thread::spawn(move || {
            let mut bytes = [0; 8192];
            while let Ok(count) = reader.read(&mut bytes) {
                if count == 0 || output.blocking_send(bytes[..count].to_vec()).is_err() {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            while let Some(command) = commands.blocking_recv() {
                let result = match command {
                    Command::Write(bytes) => writer.write_all(&bytes),
                    Command::Resize(size) => {
                        pair.master.resize(size).map_err(std::io::Error::other)
                    }
                };
                if result.is_err() {
                    break;
                }
            }
            // portable-pty's writer sends newline + EOF on drop. Reap the attach
            // client first, so closing a socket cannot send Ctrl+D to the Shell.
            drop(guard);
            let _ = child.wait();
        });
        Ok(Self {
            input,
            output: received,
        })
    }
}
pub(super) async fn upgrade(
    State(state): State<WebState>,
    Query(query): Query<TerminalRequest>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let target = state
        .app
        .attach_terminal(query.project_id, query.terminal_id)
        .await
        .map_err(ApiError::from)?;
    let slot = state
        .terminal_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::Conflict("最多同时打开 8 个终端".into()))?;
    Ok(ws
        .max_message_size(65536)
        .on_upgrade(move |socket| async move {
            let _slot = slot;
            run(socket, target, state).await;
        }))
}
async fn run(mut socket: WebSocket, target: TerminalAttachment, state: WebState) {
    let pty = tokio::task::spawn_blocking(move || Pty::start(target))
        .await
        .map_err(anyhow::Error::from)
        .and_then(std::convert::identity);
    let mut pty = match pty {
        Ok(pty) => pty,
        Err(error) => {
            let message = format!("无法启动终端：{error}");
            let _ = socket
                .send(Message::Text(
                    serde_json::json!({"type":"error","message":message})
                        .to_string()
                        .into(),
                ))
                .await;
            return;
        }
    };
    loop {
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            bytes = pty.output.recv() => {
                let Some(bytes) = bytes else {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(1),
                        socket.send(Message::Text(serde_json::json!({"type": "exit"}).to_string().into())),
                    ).await;
                    break;
                };
                tokio::select! {
                    _ = state.shutdown.cancelled() => break,
                    result = tokio::time::timeout(std::time::Duration::from_secs(10), socket.send(Message::Binary(bytes.into()))) => {
                        if !matches!(result, Ok(Ok(()))) { break; }
                    }
                }
            },
            message = socket.recv() => {
                let command = match message {
                    Some(Ok(Message::Binary(bytes))) => Some(Command::Write(bytes.to_vec())),
                    Some(Ok(Message::Text(text))) => match serde_json::from_str::<Control>(&text) {
                        Ok(Control::Resize { cols, rows }) if (2..=500).contains(&cols) && (1..=200).contains(&rows) =>
                            Some(Command::Resize(PtySize { cols, rows, pixel_width: 0, pixel_height: 0 })),
                        _ => break,
                    },
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    _ => None,
                };
                if let Some(command) = command {
                    tokio::select! {
                        _ = state.shutdown.cancelled() => break,
                        result = pty.input.send(command) => if result.is_err() { break; },
                    }
                }
            },
        }
    }
    drop(pty);
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        socket.send(Message::Close(None)),
    )
    .await;
}
