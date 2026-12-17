//! Chromium drives the ordinary RPC client; the pipe substitutes for WebSocket
//! I/O, not for admission, RPC responses, publications, or the resource handler.
use super::*;
use anyhow::{ensure, Context};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{path::Path, process::Stdio};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
};

struct BrowserModel(Arc<Semaphore>);
impl ModelClient for BrowserModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        use ash_core::Content;
        assert_eq!(
            request.context.current().unwrap().0.content,
            [
                Content::Text("first slot".into()),
                Content::Image {
                    media_type: "image/png".into(),
                    data: png().into()
                },
                Content::Text("last slot".into()),
            ]
        );
        assert!(request.context.history().is_empty());
        let gate = self.0.clone();
        Ok(Box::pin(
            stream::iter([
                Ok(ModelEvent::Reasoning(format!(
                    "{}BROWSER_DETAIL_TAIL",
                    "核🙂".repeat(400)
                ))),
                Ok(ModelEvent::Text("中🙂".into())),
            ])
            .chain(
                stream::iter([" streaming", " done offline"])
                    .then(move |text| {
                        let gate = gate.clone();
                        async move {
                            gate.acquire_owned().await.unwrap().forget();
                            Ok(ModelEvent::Text(text.into()))
                        }
                    })
                    .chain(stream::once(async {
                        Ok(ModelEvent::Stop(StopReason::EndTurn))
                    })),
            ),
        ))
    }
}

#[derive(serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum FromBrowser {
    Open { socket: u64 },
    Close { socket: u64 },
    Frame { socket: u64, raw: String },
    Advance,
    FinishTool { id: u64, slot: usize },
    Settle { id: u64, session_id: SessionId },
    Attachment { id: u64, uri: String },
}

struct Socket {
    id: u64,
    connection: Arc<Connection>,
    outbound: mpsc::Receiver<Outbound>,
    terminal: mpsc::Receiver<AppError>,
    _close: tokio_util::sync::DropGuard,
}

impl Socket {
    async fn recv(&mut self) -> anyhow::Result<Outbound> {
        tokio::select! {
            reason = self.terminal.recv() => anyhow::bail!("RPC connection stopped: {reason:?}"),
            frame = self.outbound.recv() => frame.context("RPC FIFO closed"),
        }
    }
}

async fn write_line(to_browser: &mut ChildStdin, message: Value) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(&message)?;
    line.push(b'\n');
    Ok(to_browser.write_all(&line).await?)
}

pub(super) enum BrowserGates<'a> {
    Mixed(&'a Semaphore),
    History(SessionId, &'a Semaphore),
    Compact(&'a Semaphore),
    Context(&'a Semaphore),
    Tools {
        answer: &'a Semaphore,
        calls: &'a [Arc<Semaphore>; 2],
        completed: &'a [Arc<Semaphore>; 2],
    },
}

impl BrowserGates<'_> {
    fn answer(&self) -> &Semaphore {
        match self {
            Self::Mixed(gate)
            | Self::History(_, gate)
            | Self::Compact(gate)
            | Self::Context(gate)
            | Self::Tools { answer: gate, .. } => gate,
        }
    }

    async fn finish_tool(&self, slot: usize) -> anyhow::Result<()> {
        let Self::Tools {
            calls, completed, ..
        } = self
        else {
            anyhow::bail!("tool gate in a non-tool journey");
        };
        let index = slot
            .checked_sub(1)
            .filter(|&i| i < calls.len())
            .context("unknown tool slot")?;
        calls[index].add_permits(1);
        tokio::time::timeout(Duration::from_secs(5), completed[index].acquire())
            .await
            .with_context(|| format!("arithmetic slot {slot} did not complete"))??
            .forget();
        if slot == 2 {
            ensure!(
                completed[0].available_permits() == 0,
                "first call must still be gated"
            );
        }
        Ok(())
    }
}

async fn drive(
    app: &Arc<App>,
    gates: BrowserGates<'_>,
    mut to_browser: ChildStdin,
    from_browser: ChildStdout,
) -> anyhow::Result<()> {
    let router = crate::router(app.clone()).unwrap();
    let mut commands = BufReader::new(from_browser).lines();
    write_line(
        &mut to_browser,
        json!({"history": match &gates { BrowserGates::History(id, _) => Some(id), _ => None }, "png": PNG, "tools": matches!(gates, BrowserGates::Tools { .. }), "compact": matches!(gates, BrowserGates::Compact(_)), "context": matches!(gates, BrowserGates::Context(_))}),
    )
    .await?;
    let mut active: Option<Socket> = None;
    let mut compaction = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            joined = compaction.join_next(), if !compaction.is_empty() => {
                joined.expect("nonempty compaction set")?;
            }
            line = commands.next_line() => {
                let Some(line) = line? else { return Ok(()) };
                match serde_json::from_str(&line)? {
                    FromBrowser::Open { socket } => {
                        let (connection, outbound, terminal) = connection_with_terminal(app.clone());
                        active = Some(Socket { id: socket, _close: connection.closed.clone().drop_guard(), connection, outbound, terminal });
                    }
                    FromBrowser::Close { socket } => {
                        if active.as_ref().is_some_and(|active| active.id == socket) {
                            active = None;
                        }
                    }
                    FromBrowser::Frame { socket, raw } => {
                        let active = active.as_ref().filter(|active| active.id == socket).context("frame for a closed test socket")?;
                        let request = serde_json::from_str(&raw)?;
                        match admit_request(request, 0) {
                            // Compact replies at completion; keep piping its live
                            // publication and model gate through this same socket.
                            Ok((calls, false)) if matches!(gates, BrowserGates::Compact(_)) &&
                                matches!(calls.as_slice(), [Call::MethodCall(call)] if call.method == "session/compact") => {
                                let connection = active.connection.clone();
                                compaction.spawn(async move { respond(&connection, calls, false).await });
                            }
                            Ok((calls, batch)) => respond(&active.connection, calls, batch).await,
                            Err(response) => active.connection.emit(&response),
                        }
                    }
                    FromBrowser::Advance => gates.answer().add_permits(1),
                    FromBrowser::FinishTool { id, slot } => {
                        gates.finish_tool(slot).await?;
                        write_line(&mut to_browser, json!({"id": id})).await?;
                    }
                    FromBrowser::Settle { id, session_id } => {
                        ensure!(active.is_some(), "catalog must remain connected during settlement");
                        gates.answer().add_permits(1);
                        app.drain(session_id).await?;
                        write_line(&mut to_browser, json!({"id": id})).await?;
                    }
                    FromBrowser::Attachment { id, uri } => {
                        let request = Request::builder().uri(uri).body(Body::empty())?;
                        ensure!(request.uri().authority().is_none() && request.uri().path() == "/api/session/attachment", "unexpected browser resource path");
                        let response = router.clone().oneshot(request).await?;
                        let (parts, body) = response.into_parts();
                        let headers = parts.headers.iter().map(|(name, value)| Ok((name.as_str(), value.to_str()?)))
                            .collect::<Result<std::collections::BTreeMap<_, _>, axum::http::header::ToStrError>>()?;
                        let body = to_bytes(body, 128 * 1024).await?;
                        write_line(&mut to_browser, json!({"id": id, "status": parts.status.as_u16(), "headers": headers, "body": STANDARD.encode(body)})).await?;
                    }
                }
            }
            frame = async {
                match &mut active {
                    Some(active) => Ok::<_, anyhow::Error>((active.id, active.recv().await?)),
                    None => std::future::pending().await,
                }
            } => {
                let (socket, item) = frame?;
                write_line(&mut to_browser, json!({"socket": socket, "raw": item.text})).await?;
            }
        }
    }
}

#[tokio::test]
#[ignore = "requires cached Node, Vite/Solid dependencies, and Playwright Chromium"]
async fn chromium_mixed_followup_recovers_from_real_backend() -> anyhow::Result<()> {
    let gate = Arc::new(Semaphore::new(0));
    let (app, _) = App::session_fixture(Arc::new(BrowserModel(gate.clone()))).await?;
    run_browser(app, BrowserGates::Mixed(&gate)).await
}

#[tokio::test]
#[ignore = "requires cached Node, Vite/Solid dependencies, and Playwright Chromium"]
async fn chromium_edits_and_copies_history() -> anyhow::Result<()> {
    let gate = Arc::new(Semaphore::new(4));
    let (app, project) = App::session_fixture(Arc::new(TextModel(gate.clone()))).await?;
    let id = SessionId::new();
    let scope = app.create_session(id, project, None).await?;
    for input in [mixed_input(), ash_core::Input::user("what did I ask?")] {
        app.send(
            scope.branch_id,
            ItemId::new(),
            input,
            ash_core::InputMode::Followup,
        )
        .await?;
        app.drain(id).await?;
    }
    run_browser(app, BrowserGates::History(id, &gate)).await
}

pub(super) async fn run_browser(app: App, gates: BrowserGates<'_>) -> anyhow::Result<()> {
    let app = Arc::new(app);
    let web = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web");
    let mut child = Command::new("node")
        .current_dir(web)
        .arg("test-fixtures/session-backend.js")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdin = child.stdin.take().context("browser stdin")?;
    let stdout = child.stdout.take().context("browser stdout")?;
    let run = tokio::time::timeout(Duration::from_secs(60), async {
        drive(&app, gates, stdin, stdout).await?;
        let status = child.wait().await?;
        ensure!(status.success(), "browser helper exited with {status}");
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("browser integration timed out")
    .and_then(|result| result);
    if run.is_err() {
        child.kill().await?;
    }
    let shutdown = tokio::time::timeout(Duration::from_secs(5), app.shutdown()).await;
    run?;
    shutdown??;
    Ok(())
}
