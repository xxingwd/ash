//! Isolated profile of the real Turn/Item transactions and bounded RPC reads.
//! Run `[turns=400] [tools_per_turn=1] [argument_bytes=512]`; set
//! ASH_PROFILE_BYTES_PER_SECOND to throttle server-to-client TCP bytes.
//! `--copy <current-schema-temporary-directory> [--serve]` never accepts a user data path.
use ash_app::{turns, App, AppConfig, Models, DETAIL_BYTES, HISTORY_LIMIT, ITEM_LIMIT};
use ash_core::{
    BranchId, InputMode, Item, ItemBody, ItemId, MessageSource, ModelClient, ModelEvent,
    ModelRequest, ModelStream, ProtocolError, ProviderData, SessionId, StopReason, ToolCallId,
    ToolOutput, ToolPreview, ToolProgress, TurnId, TurnResult, Usage,
};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use tokio_tungstenite::{connect_async, tungstenite::Message};

struct Model;
impl ModelClient for Model {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let events = (0..100)
            .map(|_| ModelEvent::Text("中🙂stream fragment ".repeat(8)))
            .chain([ModelEvent::Stop(StopReason::EndTurn)])
            .collect::<Vec<_>>();
        Ok(Box::pin(futures::stream::unfold(
            events.into_iter(),
            |mut events| async move {
                let event = events.next()?;
                tokio::time::sleep(Duration::from_millis(4)).await;
                Some((Ok(event), events))
            },
        )))
    }
}
async fn open(path: &Path) -> anyhow::Result<Arc<App>> {
    let models = Models::from_config(serde_json::from_value(json!({"providers":{"fixture":{"api_key":"fixture","models":{"m":{"protocol":"openai","context_window":200000}}}}}))?)?
        .with_client("fixture/m", Arc::new(Model))?;
    Ok(Arc::new(
        App::open(
            AppConfig {
                data_dir: path.into(),
                ..Default::default()
            },
            Arc::new(models),
        )
        .await?,
    ))
}

/// Tasks only listen on ports allocated by the OS and are aborted on every exit.
struct Server {
    address: std::net::SocketAddr,
    socket_address: std::net::SocketAddr,
    tasks: Vec<JoinHandle<()>>,
}
impl Server {
    async fn start(app: Arc<App>, bytes_per_second: u64) -> anyhow::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, ash_web::router(app)).await {
                eprintln!("profile server: {error}");
            }
        });
        let mut tasks = vec![server];
        let socket_address = if bytes_per_second == 0 {
            address
        } else {
            let relay = TcpListener::bind("127.0.0.1:0").await?;
            let relay_address = relay.local_addr()?;
            // The profile owns one WebSocket. This relay forwards its real TCP
            // stream, including the handshake, in bounded bandwidth-sized chunks.
            tasks.push(tokio::spawn(async move {
                let result: std::io::Result<()> = async {
                    let (client, _) = relay.accept().await?;
                    let upstream = TcpStream::connect(address).await?;
                    let (mut client_read, mut client_write) = client.into_split();
                    let (mut server_read, mut server_write) = upstream.into_split();
                    let upload = tokio::io::copy(&mut client_read, &mut server_write);
                    let download = async {
                        let mut buffer = [0u8; 4096];
                        loop {
                            let count = server_read.read(&mut buffer).await?;
                            if count == 0 { return Ok::<_, std::io::Error>(()); }
                            tokio::time::sleep(Duration::from_secs_f64(count as f64 / bytes_per_second as f64)).await;
                            client_write.write_all(&buffer[..count]).await?;
                        }
                    };
                    tokio::select! { result = upload => result.map(|_| ()), result = download => result }
                }.await;
                if let Err(error) = result { eprintln!("profile relay: {error}"); }
            }));
            relay_address
        };
        Ok(Self {
            address,
            socket_address,
            tasks,
        })
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}
type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;
async fn connect(server: &Server) -> anyhow::Result<Socket> {
    let (mut socket, _) = connect_async(format!("ws://{}/rpc", server.socket_address)).await?;
    send(&mut socket, 1, "initialize", json!({"protocol_version":19})).await?;
    let (reply, _) = receive(&mut socket).await?;
    anyhow::ensure!(
        reply["id"] == 1 && reply.get("error").is_none(),
        "initialize failed: {reply}"
    );
    Ok(socket)
}
async fn send(socket: &mut Socket, id: u64, method: &str, params: Value) -> anyhow::Result<()> {
    socket
        .send(Message::Text(
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
                .to_string()
                .into(),
        ))
        .await?;
    Ok(())
}
async fn receive(socket: &mut Socket) -> anyhow::Result<(Value, usize)> {
    let frame = tokio::time::timeout(Duration::from_secs(120), socket.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("profile socket closed"))??;
    let text = frame.to_text()?;
    Ok((serde_json::from_str(text)?, text.len()))
}
struct Sample {
    value: Value,
    bytes: usize,
    elapsed: Duration,
}
impl Sample {
    fn metrics(&self) -> Value {
        json!({"read_ms":self.elapsed.as_secs_f64()*1000.,"wire_bytes":self.bytes})
    }
}
async fn subscribe(socket: &mut Socket, id: u64, scope: Value) -> anyhow::Result<(String, Sample)> {
    let started = Instant::now();
    send(
        socket,
        id,
        "subscription/subscribe",
        json!({"scope":scope,"history_limit":HISTORY_LIMIT}),
    )
    .await?;
    let mut bytes = 0;
    let mut subscription = None;
    let mut snapshot = None;
    loop {
        let (packet, size) = receive(socket).await?;
        bytes += size;
        if packet["id"] == id {
            anyhow::ensure!(packet.get("error").is_none(), "subscribe failed: {packet}");
            subscription = packet
                .pointer("/result/subscription_id")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        if packet["method"] == "snapshot" {
            snapshot = Some((
                packet["params"]["subscription_id"].clone(),
                packet["params"]["snapshot"].clone(),
            ));
        }
        if let (Some(subscription), Some((owner, value))) = (&subscription, &snapshot) {
            if owner == subscription {
                return Ok((
                    subscription.clone(),
                    Sample {
                        value: value.clone(),
                        bytes,
                        elapsed: started.elapsed(),
                    },
                ));
            }
        }
    }
}
async fn page(
    socket: &mut Socket,
    id: u64,
    method: &str,
    mut params: Value,
    subscription: &str,
) -> anyhow::Result<Sample> {
    let request = format!("profile-{id}");
    params["subscription_id"] = subscription.into();
    params["request_id"] = request.clone().into();
    let started = Instant::now();
    send(socket, id, method, params).await?;
    let mut bytes = 0;
    let mut acknowledged = false;
    let mut result = None;
    loop {
        let (packet, size) = receive(socket).await?;
        bytes += size;
        if packet["id"] == id {
            anyhow::ensure!(packet.get("error").is_none(), "read rejected: {packet}");
            acknowledged = true;
        }
        if packet["method"] == "page"
            && packet["params"]["request_id"] == request
            && packet["params"]["subscription_id"] == subscription
        {
            result = Some(packet["params"]["page"].clone());
        }
        if let (true, Some(value)) = (acknowledged, &result) {
            return Ok(Sample {
                value: value.clone(),
                bytes,
                elapsed: started.elapsed(),
            });
        }
    }
}
fn public_overviews(value: &Value) -> anyhow::Result<()> {
    let text = value.to_string();
    anyhow::ensure!(
        !text.contains("PRIVATE_TOOL_OUTPUT") && !text.contains("PRIVATE_PROVIDER"),
        "private payload leaked into overview"
    );
    if let Some(items) = value.get("items").and_then(Value::as_array) {
        for item in items {
            anyhow::ensure!(
                item.get("provider").is_none(),
                "provider metadata in overview"
            );
            if item["body"]["kind"] == "tool" {
                for field in ["input", "result", "progress"] {
                    anyhow::ensure!(
                        item["body"].get(field).is_none(),
                        "private tool {field} in overview"
                    );
                }
            }
        }
    }
    Ok(())
}
fn memory_mib() -> anyhow::Result<f64> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    let kib: u64 = status
        .lines()
        .find_map(|line| {
            line.strip_prefix("VmRSS:")?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .ok_or_else(|| anyhow::anyhow!("VmRSS missing"))?;
    Ok(kib as f64 / 1024.)
}

async fn seed(
    path: &Path,
    count: usize,
    tools: usize,
    argument_bytes: usize,
) -> anyhow::Result<(SessionId, BranchId, SessionId, BranchId, i64)> {
    let app = open(path).await?;
    let project = app.create_project(path.into(), None).await?;
    let mut sessions = Vec::new();
    for _ in 0..32 {
        let session = SessionId::new();
        app.create_session(session, project.id, None, None).await?;
        sessions.push((
            session,
            app.session(session).await?.session.selected_branch_id,
        ));
    }
    let stream_session = SessionId::new();
    app.create_session(stream_session, project.id, None, None)
        .await?;
    let stream_branch = app
        .session(stream_session)
        .await?
        .session
        .selected_branch_id;
    app.shutdown().await?;
    drop(app);
    let mut connection = rusqlite::Connection::open(path.join("ash.sqlite3"))?;
    connection.pragma_update(None, "foreign_keys", true)?;
    let schema = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let at = "2026-11-01T00:00:00Z";
    for (index, (session, branch)) in sessions.iter().enumerate() {
        for depth in 0..if index == 0 { count } else { 1 } {
            let turn_id = TurnId::new();
            turns::submit(
                &mut connection,
                &turns::SubmissionRequest {
                    branch_id: *branch,
                    item_id: ItemId::new(),
                    turn_id,
                    input: format!("fixture input {depth}").into(),
                    source: MessageSource::User,
                    mode: InputMode::Followup,
                    reply_to: None,
                    created_at: at.into(),
                },
            )?;
            let admitted = turns::admit(&mut connection, *branch, turns::Admission::Queued, at)?
                .ok_or_else(|| anyhow::anyhow!("fixture admission missing"))?;
            anyhow::ensure!(admitted.id == turn_id, "fixture admitted a different Turn");
            let items = (0..tools).map(|position| Item {
                id: ItemId::new(), session_id: *session, turn_id, position: position as u64 + 1,
                body: ItemBody::Tool { call_id: ToolCallId::from(format!("fixture-{depth}-{position}")), name: "bash".into(), preview: Box::new(ToolPreview { description: "printf fixture".into(), ..Default::default() }), progress: ToolProgress::Finished { input: json!({"command":"printf fixture","argument":"x".repeat(argument_bytes)}), result: Ok(ToolOutput { text: format!("PRIVATE_TOOL_OUTPUT:{}", "output中🙂".repeat(512)), ..Default::default() }) } },
                provider: Some(ProviderData { route: "fixture".into(), protocol: "openai".into(), model: "m".into(), tools_hash: None, data: json!({"fixture":"PRIVATE_PROVIDER"}) }),
            }).collect();
            // This is explicitly synthetic history, not a real tool/model run.
            // Zero usage and no initial acknowledgement make no billing/delivery claim.
            turns::confirm(
                &mut connection,
                turn_id,
                &turns::Confirmation {
                    expected_next_position: 1,
                    items,
                    consume: vec![],
                    accept_initial: false,
                    usage: Usage::default(),
                },
            )?;
            turns::finish(
                &mut connection,
                turn_id,
                TurnResult::Stopped(StopReason::EndTurn),
                Usage::default(),
                at,
            )?;
        }
    }
    let legacy: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name IN ('messages','message_parts'))", [], |row| row.get(0))?;
    anyhow::ensure!(!legacy, "profile must use target-only storage");
    Ok((
        sessions[0].0,
        sessions[0].1,
        stream_session,
        stream_branch,
        schema,
    ))
}

async fn read_profile(
    socket: &mut Socket,
    session: SessionId,
    branch: BranchId,
) -> anyhow::Result<Value> {
    let (subscription, snapshot) =
        subscribe(socket, 2, json!({"kind":"session","session_id":session})).await?;
    public_overviews(&snapshot.value)?;
    let history = page(
        socket,
        3,
        "session/history",
        json!({"branch_id":branch,"position":{"kind":"latest"},"limit":HISTORY_LIMIT}),
        &subscription,
    )
    .await?;
    anyhow::ensure!(
        history.value["kind"] == "history",
        "history failed: {}",
        history.value
    );
    let turns = history.value["page"]["turns"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("history turns missing"))?;
    anyhow::ensure!(turns.len() <= HISTORY_LIMIT, "history limit exceeded");
    public_overviews(&history.value["page"])?;
    let turn = turns
        .last()
        .ok_or_else(|| anyhow::anyhow!("profile requires confirmed history"))?["id"]
        .clone();
    let timeline = page(
        socket,
        4,
        "session/timeline",
        json!({"session_id":session,"turn_id":turn,"position":{"kind":"latest"}}),
        &subscription,
    )
    .await?;
    let group = timeline.value["page"]["rows"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["kind"] == "group"))
        .ok_or_else(|| anyhow::anyhow!("profile requires a visible process group"))?;
    let items = page(
        socket,
        5,
        "session/groupItems",
        json!({"session_id":session,"turn_id":turn,"group":{"start":group["start"],"end":group["end"]},"position":{"kind":"latest"}}),
        &subscription,
    )
    .await?;
    anyhow::ensure!(
        items.value["kind"] == "items",
        "items failed: {}",
        items.value
    );
    let overviews = items.value["page"]["items"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("item page missing"))?;
    anyhow::ensure!(overviews.len() <= ITEM_LIMIT, "item limit exceeded");
    public_overviews(&items.value["page"])?;
    let tool = overviews
        .iter()
        .find(|item| item["body"]["kind"] == "tool")
        .ok_or_else(|| anyhow::anyhow!("profile requires a visible Tool Item"))?;
    let detail = page(
        socket,
        6,
        "session/itemDetail",
        json!({"session_id":session,"item_id":tool["id"]}),
        &subscription,
    )
    .await?;
    let detail_value = match detail.value["kind"].as_str() {
        Some("item_detail") => {
            anyhow::ensure!(
                detail.value["detail"]["id"] == tool["id"],
                "detail identity changed"
            );
            anyhow::ensure!(
                serde_json::to_vec(&detail.value["detail"])?.len() <= DETAIL_BYTES,
                "detail budget exceeded"
            );
            anyhow::ensure!(
                !detail.value.to_string().contains("PRIVATE_PROVIDER"),
                "provider metadata leaked into detail"
            );
            json!({"kind":"item_detail","input_bytes":serde_json::to_vec(&detail.value["detail"]["body"]["input"] )?.len()})
        }
        Some("error") => {
            anyhow::ensure!(
                detail.value["error"]["kind"] == "item_too_large",
                "unexpected detail error: {}",
                detail.value
            );
            detail.value.clone()
        }
        _ => anyhow::bail!("unexpected detail page: {}", detail.value),
    };
    Ok(
        json!({"snapshot":snapshot.metrics(),"history":history.metrics(),"loaded_turns":turns.len(),"timeline":timeline.metrics(),"items":items.metrics(),"loaded_items":overviews.len(),"detail":detail.metrics(),"detail_result":detail_value}),
    )
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let bandwidth = std::env::var("ASH_PROFILE_BYTES_PER_SECOND")
        .ok()
        .map(|value| value.parse())
        .transpose()?
        .unwrap_or(0);
    if args.first().map(String::as_str) == Some("--copy") {
        let path = args
            .get(1)
            .ok_or_else(|| anyhow::anyhow!("expected a current-schema temporary data copy"))?;
        return profile_copy(
            Path::new(path),
            args.get(2).map(String::as_str) == Some("--serve"),
            bandwidth,
        )
        .await;
    }
    let count: usize = args.first().map(String::as_str).unwrap_or("400").parse()?;
    let tools: usize = args.get(1).map(String::as_str).unwrap_or("1").parse()?;
    let argument_bytes: usize = args.get(2).map(String::as_str).unwrap_or("512").parse()?;
    anyhow::ensure!(
        count > 0 && tools > 0,
        "turn and tool counts must be positive"
    );
    let temp = tempfile::Builder::new()
        .prefix("ash-read-profile-")
        .tempdir()?;
    let (session, branch, stream_session, stream_branch, schema) =
        seed(temp.path(), count, tools, argument_bytes).await?;
    let app = open(temp.path()).await?;
    let server = Server::start(app.clone(), bandwidth).await?;
    let mut socket = connect(&server).await?;
    let rss_before = memory_mib()?;
    let reads = read_profile(&mut socket, session, branch).await?;
    let rss_after = memory_mib()?;
    let (subscription, _) = subscribe(
        &mut socket,
        6,
        json!({"kind":"session","session_id":stream_session}),
    )
    .await?;
    let started = Instant::now();
    app.followup(stream_branch, ItemId::new(), "stream".into(), None)
        .await?;
    let mut bytes = 0;
    let mut publications = 0;
    loop {
        let (packet, size) = receive(&mut socket).await?;
        bytes += size;
        if packet["params"]["subscription_id"] != subscription {
            continue;
        }
        publications += 1;
        if packet
            .pointer("/params/event/update/state/kind")
            .and_then(Value::as_str)
            == Some("finished")
        {
            break;
        }
    }
    println!(
        "{}",
        json!({"source":"synthetic-target-transactions","fixture_usage":"zero; no provider billing or delivery claim","schema":schema,"history_turns":count,"tools_per_turn":tools,"argument_bytes":argument_bytes,"bytes_per_second":bandwidth,"limits":{"history":HISTORY_LIMIT,"items":ITEM_LIMIT,"detail_bytes":DETAIL_BYTES},"reads":reads,"rss_before_mib":rss_before,"rss_after_mib":rss_after,"stream":{"elapsed_ms":started.elapsed().as_secs_f64()*1000.,"wire_bytes":bytes,"publications":publications}})
    );
    socket.close(None).await?;
    app.shutdown().await?;
    drop(server);
    Ok(())
}

async fn profile_copy(path: &Path, serve: bool, bandwidth: u64) -> anyhow::Result<()> {
    let path = path.canonicalize()?;
    anyhow::ensure!(
        path.starts_with(std::env::temp_dir().canonicalize()?),
        "--copy requires a temporary data directory"
    );
    let connection = rusqlite::Connection::open_with_flags(
        path.join("ash.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let schema: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    require_current_schema(schema)?;
    let (session, project, branch): (String, String, String) = connection.query_row("SELECT s.id,s.project_id,s.selected_branch_id FROM sessions s JOIN items i ON i.session_id=s.id WHERE i.kind='tool' GROUP BY s.id ORDER BY sum(length(i.body)) DESC LIMIT 1", [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
    drop(connection);
    let started = Instant::now();
    let app = open(&path).await?;
    let open_ms = started.elapsed().as_secs_f64() * 1000.;
    let server = Server::start(app.clone(), if serve { 0 } else { bandwidth }).await?;
    if serve {
        println!(
            "{}",
            json!({"url":format!("http://{}",server.address),"project_id":project,"session_id":session})
        );
        tokio::signal::ctrl_c().await?;
    } else {
        let mut socket = connect(&server).await?;
        let reads = read_profile(&mut socket, session.parse()?, branch.parse()?).await?;
        println!(
            "{}",
            json!({"source":"migrated-temporary-copy","schema":schema,"open_ms":open_ms,"bytes_per_second":bandwidth,"reads":reads,"rss_mib":memory_mib()?})
        );
        socket.close(None).await?;
    }
    app.shutdown().await?;
    drop(server);
    Ok(())
}

fn require_current_schema(schema: i64) -> anyhow::Result<()> {
    anyhow::ensure!(
        schema == ash_migrate::CURRENT_SCHEMA_VERSION,
        "--copy requires a temporary copy already at schema {}; found {schema}; migrate the copy separately before profiling",
        ash_migrate::CURRENT_SCHEMA_VERSION
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn current_copy_profiles_without_migration() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), 1, 1, 16).await.unwrap();
        profile_copy(dir.path(), false, 0).await.unwrap();
        assert!(!std::fs::read_dir(dir.path()).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".backup")
        }));
    }

    #[tokio::test]
    async fn old_copy_is_rejected_without_migration_or_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ash.sqlite3");
        let db = rusqlite::Connection::open(&path).unwrap();
        let old = ash_migrate::CURRENT_SCHEMA_VERSION - 1;
        db.pragma_update(None, "user_version", old).unwrap();
        drop(db);
        let error = profile_copy(dir.path(), false, 0).await.unwrap_err();
        assert!(error.to_string().contains(&format!("found {old}")));
        let db = rusqlite::Connection::open(&path).unwrap();
        let version: i64 = db
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, old);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn copy_requires_current_schema_without_migration() {
        let current = ash_migrate::CURRENT_SCHEMA_VERSION;
        assert!(require_current_schema(current).is_ok());
        for version in [0, current - 1, current + 1] {
            let error = require_current_schema(version).unwrap_err().to_string();
            assert!(error.contains(&format!("found {version}")));
        }
    }
}
