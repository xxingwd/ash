//! Isolated release profile for the current storage and RPC contracts.
use ash_app::{App, AppConfig, Models};
use ash_core::{
    MessageId, ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, SessionId,
    StopReason,
};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    sync::Arc,
    time::{Duration, Instant},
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
fn models() -> Arc<Models> {
    Arc::new(Models::from_config(serde_json::from_value(json!({"providers":{"fixture":{"api_key":"fixture","models":{"m":{"protocol":"openai","context_window":200000}}}}})).unwrap()).unwrap().with_client("fixture/m", Arc::new(Model)).unwrap())
}
async fn open(path: &std::path::Path) -> anyhow::Result<Arc<App>> {
    Ok(Arc::new(
        App::open(
            AppConfig {
                data_dir: path.into(),
                ..Default::default()
            },
            models(),
        )
        .await?,
    ))
}
type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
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
    let frame = socket
        .next()
        .await
        .ok_or_else(|| anyhow::anyhow!("closed"))??;
    let text = frame.to_text()?;
    Ok((serde_json::from_str(text)?, text.len()))
}
async fn snapshot(socket: &mut Socket, id: u64, scope: Value) -> anyhow::Result<(Value, usize)> {
    send(
        socket,
        id,
        "subscription/subscribe",
        json!({"scope":scope,"history_limit":5}),
    )
    .await?;
    let mut bytes = 0;
    loop {
        let (value, size) = receive(socket).await?;
        bytes += size;
        anyhow::ensure!(value.get("error").is_none(), "{value}");
        if let Some(snapshot) = value
            .pointer("/result/snapshot")
            .or_else(|| value.pointer("/params/snapshot"))
        {
            return Ok((snapshot.clone(), bytes));
        }
    }
}
fn memory_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|line| {
            line.strip_prefix("VmRSS:")?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .unwrap_or(0)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--copy") {
        let path = std::path::PathBuf::from(
            std::env::args()
                .nth(2)
                .ok_or_else(|| anyhow::anyhow!("expected a migrated temporary data copy"))?,
        );
        return profile_copy(&path).await;
    }
    let count: usize = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "400".into())
        .parse()?;
    let parts_per_message: usize = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "1".into())
        .parse()?;
    let argument_bytes: usize = std::env::args()
        .nth(3)
        .unwrap_or_else(|| "256".into())
        .parse()?;
    let temp = tempfile::Builder::new()
        .prefix("ash-read-profile-")
        .tempdir()?;
    let app = open(temp.path()).await?;
    let project = app.create_project(temp.path().into(), None).await?;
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
    let mut connection = rusqlite::Connection::open(temp.path().join("ash.sqlite3"))?;
    let schema: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let tx = connection.transaction()?;
    let at = "2026-11-01T00:00:00.000000000Z";
    let mut result_identity = None;
    for (index, (session, branch)) in sessions.iter().enumerate() {
        let mut parent: Option<String> = None;
        for depth in 0..if index == 0 { count } else { 1 } {
            let message = MessageId::new();
            tx.execute("INSERT INTO messages(id,session_id,branch_id,parent_id,depth,role,kind,execution_kind,started_at,created_at) VALUES(?1,?2,?3,?4,?5,'assistant','normal','running',?6,?6)", rusqlite::params![message.to_string(),session.to_string(),branch.to_string(),parent,depth as i64,at])?;
            let mut public_bytes = 1024;
            for position in 0..parts_per_message {
                let part = ash_core::PartId::new();
                let output = json!({"Ok":{"text":"output中🙂".repeat(512),"attachments":[]}});
                let body = json!({"kind":"tool","call_id":format!("call-{depth}-{position}"),"name":"bash","progress":{"kind":"finished","preview":{"description":"printf fixture","resource":null,"changes":null,"waiting_for_agent":false},"result":{"success":true}}});
                let input =
                    json!({"command":"printf fixture","argument":"x".repeat(argument_bytes)});
                public_bytes += body.to_string().len() + 160;
                tx.execute("INSERT INTO message_parts(id,message_id,position,kind,payload,result_payload,input_payload) VALUES(?1,?2,?3,'tool',?4,?5,?6)",rusqlite::params![part.to_string(),message.to_string(),position as i64,body.to_string(),output.to_string(),input.to_string()])?;
                if index == 0 {
                    result_identity = Some((message, part));
                }
            }
            tx.execute(
                "UPDATE messages SET public_bytes=?1 WHERE id=?2",
                rusqlite::params![public_bytes as i64, message.to_string()],
            )?;
            tx.execute("UPDATE messages SET execution_kind='finished',finished_at=?1,result=?2 WHERE id=?3",rusqlite::params![at,json!({"kind":"yielded"}).to_string(),message.to_string()])?;
            parent = Some(message.to_string());
        }
        tx.execute(
            "UPDATE branches SET head_message_id=?1 WHERE id=?2",
            rusqlite::params![parent, branch.to_string()],
        )?;
    }
    tx.commit()?;
    drop(connection);
    let open_at = Instant::now();
    let app = open(temp.path()).await?;
    let open_ms = open_at.elapsed().as_secs_f64() * 1000.;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let serving = app.clone();
    let server = tokio::spawn(async move { ash_web::serve(serving, listener).await });
    let (mut socket, _) = connect_async(format!("ws://{address}/rpc")).await?;
    send(&mut socket, 1, "initialize", json!({"protocol_version":7})).await?;
    let (initialized, _) = receive(&mut socket).await?;
    anyhow::ensure!(initialized.get("error").is_none(), "{initialized}");
    let (_, project_bytes) = snapshot(
        &mut socket,
        2,
        json!({"kind":"project","project_id":project.id}),
    )
    .await?;
    let before = memory_kib();
    let started = Instant::now();
    let (history, history_bytes) = snapshot(
        &mut socket,
        3,
        json!({"kind":"session","session_id":sessions[0].0}),
    )
    .await?;
    let history_ms = started.elapsed().as_secs_f64() * 1000.;
    let after = memory_kib();
    let result_bytes;
    let input_bytes;
    {
        let (message, part) = result_identity.unwrap();
        send(
            &mut socket,
            4,
            "session/toolResult",
            json!({"session_id":sessions[0].0,"message_id":message,"part_id":part}),
        )
        .await?;
        result_bytes = receive(&mut socket).await?.1;
    }
    {
        let (message, part) = result_identity.unwrap();
        send(
            &mut socket,
            40,
            "session/toolInput",
            json!({"session_id":sessions[0].0,"message_id":message,"part_id":part}),
        )
        .await?;
        let (response, bytes) = receive(&mut socket).await?;
        anyhow::ensure!(response.get("error").is_none(), "{response}");
        input_bytes = bytes;
    }
    snapshot(
        &mut socket,
        5,
        json!({"kind":"session","session_id":stream_session}),
    )
    .await?;
    let started = Instant::now();
    app.send(stream_branch, MessageId::new(), "stream".into(), None)
        .await?;
    let mut stream_bytes = 0;
    let mut publications = 0;
    loop {
        let (value, bytes) = receive(&mut socket).await?;
        stream_bytes += bytes;
        publications += 1;
        let event = value.pointer("/params/event");
        if event
            .and_then(|e| {
                e.pointer("/message/execution/kind")
                    .or_else(|| e.pointer("/update/state/execution/kind"))
            })
            .and_then(Value::as_str)
            == Some("finished")
        {
            break;
        }
    }
    println!(
        "{}",
        json!({"schema":schema,"history_count":count,"parts_per_message":parts_per_message,"argument_bytes":argument_bytes,"loaded_messages":history["messages"].as_array().map(Vec::len),"open_ms":open_ms,"history_ms":history_ms,"history_wire_bytes":history_bytes,"project_wire_bytes":project_bytes,"one_result_wire_bytes":result_bytes,"one_input_wire_bytes":input_bytes,"rss_before_kib":before,"rss_after_kib":after,"stream_wire_bytes":stream_bytes,"stream_publications":publications,"stream_ms":started.elapsed().as_secs_f64()*1000.})
    );
    socket.close(None).await?;
    server.abort();
    app.shutdown().await?;
    Ok(())
}

/// Read a migrated temporary copy; never open a live user database here.
async fn profile_copy(path: &std::path::Path) -> anyhow::Result<()> {
    let path = path.canonicalize()?;
    anyhow::ensure!(
        path.starts_with(std::env::temp_dir()),
        "--copy requires a temporary data directory"
    );
    let connection = rusqlite::Connection::open_with_flags(
        path.join("ash.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let (session, project): (String, String) = connection.query_row(
        "SELECT s.id,s.project_id FROM sessions s JOIN messages m ON m.session_id=s.id JOIN message_parts p ON p.message_id=m.id GROUP BY s.id ORDER BY sum(length(p.payload)+coalesce(length(p.input_payload),0)+coalesce(length(p.result_payload),0)) DESC LIMIT 1",
        [], |row| Ok((row.get(0)?,row.get(1)?)),
    )?;
    drop(connection);
    let started = Instant::now();
    let app = open(&path).await?;
    let open_ms = started.elapsed().as_secs_f64() * 1000.;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let serving = app.clone();
    let server = tokio::spawn(async move { ash_web::serve(serving, listener).await });
    if std::env::args().nth(3).as_deref() == Some("--serve") {
        println!(
            "{}",
            json!({"url":format!("http://{address}"),"project_id":project,"session_id":session})
        );
        tokio::signal::ctrl_c().await?;
        server.abort();
        app.shutdown().await?;
        return Ok(());
    }
    let (mut socket, _) = connect_async(format!("ws://{address}/rpc")).await?;
    send(&mut socket, 1, "initialize", json!({"protocol_version":7})).await?;
    let (initialized, _) = receive(&mut socket).await?;
    anyhow::ensure!(initialized.get("error").is_none(), "initialize failed");
    let mut samples = Vec::new();
    for iteration in 0..6 {
        let started = Instant::now();
        let (history, bytes) = snapshot(
            &mut socket,
            2 + iteration,
            json!({"kind":"session","session_id":session}),
        )
        .await?;
        samples.push(json!({"read_ms":started.elapsed().as_secs_f64()*1000.,"wire_bytes":bytes,"messages":history["messages"].as_array().map(Vec::len)}));
        for message in history["messages"].as_array().unwrap() {
            for part in message["parts"].as_array().unwrap() {
                if part["body"]["kind"] == "tool" {
                    let progress = &part["body"]["progress"];
                    anyhow::ensure!(
                        progress.get("input").is_none() && progress.get("input_text").is_none(),
                        "private parameters in history"
                    );
                    if progress["kind"] == "finished" {
                        anyhow::ensure!(
                            progress["result"].as_object().unwrap().len() == 1,
                            "private result in history"
                        );
                    }
                }
            }
        }
    }
    println!(
        "{}",
        json!({"source":"migrated-copy","project_id":project,"session_id":session,"open_ms":open_ms,"samples":samples,"rss_kib":memory_kib()})
    );
    socket.close(None).await?;
    server.abort();
    app.shutdown().await?;
    Ok(())
}
