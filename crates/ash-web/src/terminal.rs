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
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    time::Duration,
};
use tokio::{sync::mpsc, time::Instant};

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
    Ack { bytes: u32 },
}
impl Control {
    fn size(self) -> Option<PtySize> {
        match self {
            Self::Resize { cols, rows }
                if (2..=500).contains(&cols) && (1..=200).contains(&rows) =>
            {
                Some(PtySize {
                    cols,
                    rows,
                    pixel_width: 0,
                    pixel_height: 0,
                })
            }
            _ => None,
        }
    }
}
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    Ready,
    Detached,
    Error { message: String },
}
const OUTPUT_CHUNK: usize = 8192;
const OUTPUT_WINDOW: usize = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const INITIAL_SIZE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct OutputWindow {
    pending: usize,
}
impl OutputWindow {
    fn readable(&self) -> bool {
        self.pending <= OUTPUT_WINDOW - OUTPUT_CHUNK
    }
    fn acknowledge(&mut self, bytes: u32) -> bool {
        let bytes = bytes as usize;
        if bytes == 0 || bytes > self.pending {
            return false;
        }
        self.pending -= bytes;
        true
    }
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
    fn start(target: TerminalAttachment, size: PtySize) -> anyhow::Result<Self> {
        let pair = native_pty_system().openpty(size)?;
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
            let mut bytes = [0; OUTPUT_CHUNK];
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
async fn send_event(socket: &mut WebSocket, event: Event) -> anyhow::Result<()> {
    let text = serde_json::to_string(&event)?;
    tokio::time::timeout(
        Duration::from_secs(1),
        socket.send(Message::Text(text.into())),
    )
    .await??;
    Ok(())
}

async fn initial_size(socket: &mut WebSocket) -> Option<PtySize> {
    loop {
        match socket.recv().await?.ok()? {
            Message::Text(text) => {
                return serde_json::from_str::<Control>(&text).ok()?.size();
            }
            Message::Ping(_) | Message::Pong(_) => continue,
            _ => return None,
        }
    }
}

async fn run(mut socket: WebSocket, target: TerminalAttachment, state: WebState) {
    // Start attach at the fitted client dimensions instead of an intermediate 80x24 PTY.
    let size = tokio::select! {
        _ = state.shutdown.cancelled() => return,
        result = tokio::time::timeout(INITIAL_SIZE_TIMEOUT, initial_size(&mut socket)) => match result {
            Ok(Some(size)) => size,
            _ => {
                let _ = send_event(&mut socket, Event::Error { message: "首帧必须提供有效终端尺寸".into() }).await;
                return;
            }
        }
    };
    let pty = tokio::task::spawn_blocking(move || Pty::start(target, size))
        .await
        .map_err(anyhow::Error::from)
        .and_then(std::convert::identity);
    let mut pty = match pty {
        Ok(pty) => pty,
        Err(error) => {
            let _ = send_event(
                &mut socket,
                Event::Error {
                    message: format!("无法启动终端：{error}"),
                },
            )
            .await;
            return;
        }
    };
    if send_event(&mut socket, Event::Ready).await.is_err() {
        return;
    }
    let mut output = OutputWindow::default();
    // The deadline is armed only while unread output fills the ACK window.
    let mut stalled = None;
    loop {
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            _ = tokio::time::sleep_until(stalled.unwrap_or_else(Instant::now) + IO_TIMEOUT), if stalled.is_some() => break,
            bytes = pty.output.recv(), if output.readable() => {
                let Some(bytes) = bytes else {
                    let _ = send_event(&mut socket, Event::Detached).await;
                    break;
                };
                output.pending += bytes.len();
                if !output.readable() {
                    stalled = Some(Instant::now());
                }
                tokio::select! {
                    _ = state.shutdown.cancelled() => break,
                    result = tokio::time::timeout(IO_TIMEOUT, socket.send(Message::Binary(bytes.into()))) => {
                        if !matches!(result, Ok(Ok(()))) { break; }
                    }
                }
            },
            message = socket.recv() => {
                let command = match message {
                    Some(Ok(Message::Binary(bytes))) => Some(Command::Write(bytes.to_vec())),
                    Some(Ok(Message::Text(text))) => match serde_json::from_str::<Control>(&text) {
                        Ok(Control::Ack { bytes }) => {
                            if !output.acknowledge(bytes) { break; }
                            stalled = (!output.readable()).then(Instant::now);
                            None
                        }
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
                        result = tokio::time::timeout(IO_TIMEOUT, pty.input.send(command)) => {
                            if !matches!(result, Ok(Ok(()))) { break; }
                        },
                    }
                }
            },
        }
    }
    drop(pty);
    let _ = tokio::time::timeout(Duration::from_secs(1), socket.send(Message::Close(None))).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_waits_for_consumption_and_rejects_invalid_credit() {
        let mut window = OutputWindow::default();
        assert!(window.readable());
        window.pending = OUTPUT_WINDOW;
        assert!(!window.readable());
        assert!(!window.acknowledge(0));
        assert!(!window.acknowledge((OUTPUT_WINDOW + 1) as u32));
        assert_eq!(window.pending, OUTPUT_WINDOW);
        assert!(window.acknowledge(OUTPUT_CHUNK as u32));
        assert!(window.readable());
        assert!(window.acknowledge(window.pending as u32));
        assert_eq!(window.pending, 0);
    }
}
