//! Project terminal WebSocket transport; the App owns the PTY and screen.
use super::{ApiError, WebState};
use ash_app::{TerminalAttachment, TerminalSize};
use ash_core::{ProjectId, TerminalId};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Query, State,
    },
    response::Response,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::time::Instant;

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
    fn size(self) -> Option<TerminalSize> {
        match self {
            Self::Resize { cols, rows } => TerminalSize::new(cols, rows),
            Self::Ack { .. } => None,
        }
    }
}
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    Ready,
    Size { cols: u16, rows: u16 },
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

async fn initial_size(socket: &mut WebSocket) -> Option<TerminalSize> {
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
    let subscription = tokio::select! {
        _ = state.shutdown.cancelled() => return,
        result = tokio::time::timeout(IO_TIMEOUT, target.subscribe(size)) => result,
    };
    let mut feed = match subscription {
        Ok(Ok(feed)) => feed,
        _ => {
            let _ = send_event(
                &mut socket,
                Event::Error {
                    message: "终端不可用".into(),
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
    let mut frame = feed.snapshot.clone();
    let mut offset = 0;
    let mut sent_size = None;
    let mut stalled = None;
    let mut ended = false;
    loop {
        if ended && output.pending == 0 {
            let _ = send_event(&mut socket, Event::Detached).await;
            break;
        }
        if output.readable() && offset < frame.bytes.len() {
            if sent_size != Some(frame.size) {
                let TerminalSize { cols, rows } = frame.size;
                if send_event(&mut socket, Event::Size { cols, rows })
                    .await
                    .is_err()
                {
                    break;
                }
                sent_size = Some(frame.size);
            }
            let next = (offset + OUTPUT_CHUNK).min(frame.bytes.len());
            let bytes = frame.bytes[offset..next].to_vec();
            output.pending += bytes.len();
            offset = next;
            if !output.readable() {
                stalled = Some(Instant::now());
            }
            tokio::select! {
                _ = state.shutdown.cancelled() => break,
                result = tokio::time::timeout(IO_TIMEOUT, socket.send(Message::Binary(bytes.into()))) => {
                    if !matches!(result, Ok(Ok(()))) { break; }
                }
            }
            continue;
        }
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            _ = tokio::time::sleep_until(stalled.unwrap_or_else(Instant::now) + IO_TIMEOUT), if stalled.is_some() => break,
            result = feed.updates.recv(), if !ended && output.readable() && offset == frame.bytes.len() => match result {
                Ok(next) => { frame = next; offset = 0; }
                // A lagging client reconnects from a fresh authoritative snapshot.
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => break,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    ended = true;
                    stalled = Some(Instant::now());
                }
            },
            message = socket.recv() => match message {
                Some(Ok(Message::Binary(bytes))) => {
                    if !matches!(tokio::time::timeout(IO_TIMEOUT, feed.write(bytes.to_vec())).await, Ok(Ok(()))) { break; }
                }
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<Control>(&text) {
                    Ok(Control::Ack { bytes }) => {
                        if !output.acknowledge(bytes) { break; }
                        stalled = (ended || !output.readable()).then_some(Instant::now());
                    }
                    Ok(control) => {
                        let Some(size) = control.size() else { break };
                        if !matches!(tokio::time::timeout(IO_TIMEOUT, feed.resize(size)).await, Ok(Ok(()))) { break; }
                    }
                    Err(_) => break,
                },
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                _ => {}
            },
        }
    }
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
