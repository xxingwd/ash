//! Isolated profile of the Item watches and bounded RPC reads.
//! Run `[exchanges=400] [tools_per_exchange=1] [argument_bytes=512]`; set
//! ASH_PROFILE_BYTES_PER_SECOND to throttle server-to-client TCP bytes.
//! `--copy <current-schema-temporary-directory> [--serve]` never accepts a user data path.
use ash_app::{App, AppConfig, Models};
use ash_core::{
    BranchId, InputMode, ItemId, ModelClient, ModelEvent, ModelItem, ModelRequest, ModelStream,
    ProtocolError, SessionId, StopReason, ToolCallId,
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

struct Model {
    tools: usize,
    argument_bytes: usize,
}
impl ModelClient for Model {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        if let Some((input, items)) = request.context.current() {
            if input.text().starts_with("fixture input") {
                let done = items
                    .iter()
                    .any(|item| matches!(item.as_ref(), ModelItem::ToolCall(_)));
                let events = if done {
                    vec![
                        ModelEvent::Text("done".into()),
                        ModelEvent::Stop(StopReason::EndTurn),
                    ]
                } else {
                    (0..self.tools).map(|index| ModelEvent::ToolCall {
                        id:ToolCallId::from_provider(format!("profile-{index}")),
                        name:"read".into(),
                        arguments:json!({"path":"sample.txt","argument":"x".repeat(self.argument_bytes)}).to_string(),
                    }).chain([ModelEvent::Stop(StopReason::EndTurn)]).collect()
                };
                return Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))));
            }
        }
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
async fn open(path: &Path, tools: usize, argument_bytes: usize) -> anyhow::Result<Arc<App>> {
    let models = Models::from_config(serde_json::from_value(json!({"providers":{"fixture":{"api_key":"fixture","models":{"m":{"protocol":"openai","context_window":200000}}}}}))?)?
        .with_client("fixture/m", Arc::new(Model {tools, argument_bytes}))?;
    let config = AppConfig {
        data_dir: path.into(),
        ..Default::default()
    };
    let models = Arc::new(models);
    Ok(Arc::new(App::open(config, models).await?))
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
        let router = ash_web::router(app)?;
        let server = tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, router).await {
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
    send(&mut socket, 1, "initialize", json!({"protocol_version":24})).await?;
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
async fn page(socket: &mut Socket, id: u64, method: &str, params: Value) -> anyhow::Result<Sample> {
    let started = Instant::now();
    send(socket, id, method, params).await?;
    let mut bytes = 0;
    loop {
        let (packet, size) = receive(socket).await?;
        bytes += size;
        if packet["id"] == id {
            anyhow::ensure!(packet.get("error").is_none(), "read rejected: {packet}");
            return Ok(Sample {
                value: packet["result"].clone(),
                bytes,
                elapsed: started.elapsed(),
            });
        }
    }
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
    let app = open(path, tools, argument_bytes).await?;
    let host = &app;
    std::fs::write(path.join("sample.txt"), "output中🙂".repeat(512))?;
    let project = host.create_project(path.into(), None).await?;
    let scope = host
        .create_session(SessionId::new(), project.id, None)
        .await?;
    for index in 0..count {
        host.send(
            scope.branch_id,
            ItemId::new(),
            format!("fixture input {index}").into(),
            InputMode::Followup,
        )
        .await?;
        app.drain(scope.session_id).await?;
    }
    let stream = host
        .create_session(SessionId::new(), project.id, None)
        .await?;
    app.shutdown().await?;
    Ok((
        scope.session_id,
        scope.branch_id,
        stream.session_id,
        stream.branch_id,
        ash_migrate::ITEM_SCHEMA_VERSION,
    ))
}

async fn read_profile(
    socket: &mut Socket,
    session: SessionId,
    branch: BranchId,
) -> anyhow::Result<Value> {
    let catalog = page(socket, 2, "watch/open", json!({"kind":"catalog"})).await?;
    let snapshot = page(
        socket,
        3,
        "watch/open",
        json!({"kind":"session","session_id":session,"branch_id":branch}),
    )
    .await?;
    let through = snapshot
        .value
        .pointer("/state/history_head")
        .ok_or_else(|| anyhow::anyhow!("missing history head"))?;
    let history = page(
        socket,
        4,
        "session/history",
        json!({"session_id": session, "branch_id": branch, "through": through}),
    )
    .await?;
    let items = history.value["items"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("history items missing"))?;
    let tool = items
        .iter()
        .find(|i| i["kind"] == "tool")
        .ok_or_else(|| anyhow::anyhow!("no tool on first page"))?;
    let detail = page(
        socket,
        5,
        "session/itemDetail",
        json!({"session_id":session,"branch_id":branch,"item_id":tool["id"]}),
    )
    .await?;
    Ok(
        json!({"catalog":catalog.metrics(),"snapshot":snapshot.metrics(),"history":history.metrics(),"items":items.len(),"detail":detail.metrics()}),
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
        "exchange and tool counts must be positive"
    );
    let temp = tempfile::Builder::new()
        .prefix("ash-read-profile-")
        .tempdir()?;
    let (session, branch, stream_session, stream_branch, schema) =
        seed(temp.path(), count, tools, argument_bytes).await?;
    let app = open(temp.path(), tools, argument_bytes).await?;
    let server = Server::start(app.clone(), bandwidth).await?;
    let mut socket = connect(&server).await?;
    let rss_before = memory_mib()?;
    let reads = read_profile(&mut socket, session, branch).await?;
    let rss_after = memory_mib()?;
    let watch = page(
        &mut socket,
        6,
        "watch/open",
        json!({"kind":"session","session_id":stream_session,"branch_id":stream_branch}),
    )
    .await?;
    let started = Instant::now();
    app.send(
        stream_branch,
        ItemId::new(),
        "stream".into(),
        InputMode::Followup,
    )
    .await?;
    let id = watch.value["watch_id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing watch identity"))?;
    let mut bytes = 0;
    let mut publications = 0;
    loop {
        let (frame, size) = receive(&mut socket).await?;
        let params = &frame["params"];
        if params["watch_id"] != id {
            continue;
        }
        let events = params["events"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("watch closed: {params}"))?;
        bytes += size;
        publications += 1;
        if events.iter().any(|event| {
            event["type"] == "execution.updated" && event.get("execution_id") == Some(&Value::Null)
        }) {
            break;
        }
    }
    app.drain(stream_session).await?;
    println!(
        "{}",
        json!({"source":"synthetic-target-transactions","fixture_usage":"zero; no provider billing or delivery claim","schema":schema,"exchanges":count,"tools_per_exchange":tools,"argument_bytes":argument_bytes,"bytes_per_second":bandwidth,"reads":reads,"rss_before_mib":rss_before,"rss_after_mib":rss_after,"stream":{"elapsed_ms":started.elapsed().as_secs_f64()*1000.,"wire_bytes":bytes,"publications":publications}})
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
    let app = open(&path, 0, 0).await?;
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
        schema == ash_migrate::ITEM_SCHEMA_VERSION,
        "--copy requires a temporary copy already at schema {}; found {schema}; migrate the copy separately before profiling",
        ash_migrate::ITEM_SCHEMA_VERSION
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
        let old = ash_migrate::ITEM_SCHEMA_VERSION - 1;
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
        let current = ash_migrate::ITEM_SCHEMA_VERSION;
        assert!(require_current_schema(current).is_ok());
        for version in [0, current - 1, current + 1] {
            let error = require_current_schema(version).unwrap_err().to_string();
            assert!(error.contains(&format!("found {version}")));
        }
    }
}
