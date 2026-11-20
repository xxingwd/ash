//! Real CLI subprocess lifecycles against an owned, asynchronous local HTTP peer.
use ash_app::{App, AppConfig};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    process::{Child, Command},
    sync::oneshot,
    task::JoinHandle,
};

const ANSWER: &str = "confirmed reply";
#[cfg(target_os = "linux")]
const TEMPORARY: &str = "unconfirmed temporary delta";
#[derive(Clone, Copy)]
enum Response {
    Success,
    Unauthorized,
    #[cfg(target_os = "linux")]
    Held,
}
#[derive(Clone, Copy)]
enum Logging {
    Quiet,
    Flag,
    Environment,
}
struct Peer {
    address: std::net::SocketAddr,
    request: oneshot::Receiver<Value>,
    #[cfg(target_os = "linux")]
    delivered: oneshot::Receiver<()>,
    task: JoinHandle<()>,
}
impl Peer {
    async fn new(response: Response) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (request, received) = oneshot::channel();
        #[cfg(target_os = "linux")]
        let (delivered, sent) = oneshot::channel();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let (header_end, length) = loop {
                let mut chunk = [0; 4096];
                let count = stream.read(&mut chunk).await.unwrap();
                assert_ne!(count, 0, "CLI closed before sending the HTTP request");
                bytes.extend_from_slice(&chunk[..count]);
                if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..position]);
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            line.split_once(':')
                                .filter(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                                .map(|(_, value)| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap();
                    break (position + 4, length);
                }
            };
            while bytes.len() < header_end + length {
                let mut chunk = [0; 4096];
                let count = stream.read(&mut chunk).await.unwrap();
                assert_ne!(count, 0);
                bytes.extend_from_slice(&chunk[..count]);
            }
            request
                .send(serde_json::from_slice(&bytes[header_end..header_end + length]).unwrap())
                .unwrap();
            let (status, content_type, body) = match response {
                Response::Success => ("200 OK", "text/event-stream", concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"confirmed \"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"reply\"},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":3}}\n\n",
                    "data: [DONE]\n\n")),
                Response::Unauthorized => ("401 Unauthorized", "application/json", "{\"error\":{\"message\":\"fixture unauthorized\",\"type\":\"authentication_error\"}}"),
                #[cfg(target_os = "linux")]
                Response::Held => ("200 OK", "text/event-stream", "data: {\"choices\":[{\"delta\":{\"content\":\"unconfirmed temporary delta\"}}]}\n\n"),
            };
            #[cfg(target_os = "linux")]
            let held = matches!(response, Response::Held);
            #[cfg(not(target_os = "linux"))]
            let held = false;
            let headers = if held {
                format!("HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nConnection: close\r\n\r\n")
            } else {
                format!("HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())
            };
            stream.write_all(headers.as_bytes()).await.unwrap();
            stream.write_all(body.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
            #[cfg(target_os = "linux")]
            delivered.send(()).unwrap();
            if held {
                let mut tail = [0; 1];
                assert_eq!(
                    stream.read(&mut tail).await.unwrap(),
                    0,
                    "cancellation must release the model's TCP connection"
                );
            } else {
                stream.shutdown().await.unwrap();
            }
        });
        Self {
            address,
            request: received,
            #[cfg(target_os = "linux")]
            delivered: sent,
            task,
        }
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
struct Fixture {
    home: tempfile::TempDir,
    data: PathBuf,
}
impl Fixture {
    fn new(peer: &Peer) -> Self {
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join("data");
        std::fs::create_dir(&data).unwrap();
        std::fs::write(data.join("model.yaml"), format!("providers:\n  local:\n    base_url: http://{}\n    api_key: isolated-fixture-token\n    models:\n      model:\n        protocol: openai\n        context_window: 200000\n", peer.address)).unwrap();
        Self { home, data }
    }
    fn spawn(&self, prompt: Option<&str>, logging: Logging) -> Process {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ash"));
        command
            .current_dir(self.home.path())
            .env("HOME", self.home.path())
            .env("XDG_CONFIG_HOME", self.home.path().join("config"))
            .env("XDG_DATA_HOME", self.home.path().join("share"))
            .env("XDG_CACHE_HOME", self.home.path().join("cache"))
            .env("NO_COLOR", "1")
            .env("TERM", "dumb")
            .env_remove("ASH_MODEL")
            .env_remove("ASH_DATA_DIR")
            .args([
                "--data-dir",
                self.data.to_str().unwrap(),
                "--model",
                "local/model",
                "run",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        match logging {
            Logging::Quiet => {
                command.env("RUST_LOG", "error");
            }
            Logging::Flag => {
                command.env_remove("RUST_LOG").arg("--log");
            }
            Logging::Environment => {
                command.env("RUST_LOG", "debug");
            }
        }
        if let Some(prompt) = prompt {
            command.arg(prompt);
        }
        let mut child = command.spawn().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let stdout = tokio::spawn(async move {
            let mut bytes = vec![];
            stdout.read_to_end(&mut bytes).await.unwrap();
            bytes
        });
        let stderr = tokio::spawn(async move {
            let mut bytes = vec![];
            stderr.read_to_end(&mut bytes).await.unwrap();
            bytes
        });
        Process {
            child,
            stdout,
            stderr,
        }
    }
    #[cfg(target_os = "linux")]
    fn database(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.data.join("ash.sqlite3")).unwrap()
    }
    async fn reopen(&self) {
        let app = App::load(AppConfig {
            data_dir: self.data.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        app.shutdown().await.unwrap();
    }
}
struct Process {
    child: Child,
    stdout: JoinHandle<Vec<u8>>,
    stderr: JoinHandle<Vec<u8>>,
}
impl Process {
    async fn finish(&mut self) -> Output {
        let (status, stdout, stderr) =
            bounded(async { tokio::join!(self.child.wait(), &mut self.stdout, &mut self.stderr) })
                .await;
        Output {
            status: status.unwrap(),
            stdout: stdout.unwrap(),
            stderr: stderr.unwrap(),
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        self.stdout.abort();
        self.stderr.abort();
    }
}
async fn bounded<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("CLI lifecycle exceeded the owned IO gate")
}
fn assert_settled(data: &Path, result: &str, text: &str, usage: Option<(i64, i64)>) {
    let connection = rusqlite::Connection::open(data.join("ash.sqlite3")).unwrap();
    let (total, running, pending): (i64, i64, i64) = connection.query_row(
        "SELECT count(*), count(*) FILTER (WHERE state_kind='running'), count(*) FILTER (WHERE state_kind='pending') FROM turns",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).unwrap();
    assert_eq!((total, running, pending), (1, 0, 0));
    let (kind, detail, input_tokens, output_tokens): (String, Option<String>, i64, i64) = connection.query_row(
        "SELECT json_extract(state,'$.result.kind'), json_extract(state,'$.result.detail'), json_extract(state,'$.usage.input_tokens'), json_extract(state,'$.usage.output_tokens') FROM turns WHERE state_kind='finished'",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).unwrap();
    assert_eq!(kind, result);
    if result == "stopped" {
        assert_eq!(detail.as_deref(), Some("EndTurn"));
    }
    if let Some(expected) = usage {
        assert_eq!((input_tokens, output_tokens), expected);
    }
    let inputs: i64 = connection.query_row(
        "SELECT count(*) FROM items WHERE kind='message' AND position=0 AND json_extract(body,'$.source.kind')='user'", [], |row| row.get(0),
    ).unwrap();
    assert_eq!(inputs, 1);
    let texts: Vec<String> = connection.prepare(
        "SELECT json_extract(content.value,'$.text') FROM items, json_each(items.body,'$.content') AS content WHERE items.kind='message' AND json_extract(items.body,'$.source.kind')='assistant' AND json_extract(content.value,'$.kind')='text' ORDER BY items.position, CAST(content.key AS INTEGER)"
    ).unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(texts.concat(), text);
}

#[tokio::test]
async fn logged_success_prints_only_once_confirmed_reply_on_stdout_and_logs_and_usage_on_stderr() {
    for logging in [Logging::Flag, Logging::Environment] {
        let mut peer = Peer::new(Response::Success).await;
        let fixture = Fixture::new(&peer);
        let mut process = fixture.spawn(Some("explicit successful request"), logging);
        let output = process.finish().await;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("{ANSWER}\n")
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("DEBUG"),
            "--log/RUST_LOG must produce real debug evidence: {stderr}"
        );
        assert!(stderr.contains("[usage: 12 in / 3 out tokens"), "{stderr}");
        assert!(!stderr.contains("isolated-fixture-token"));
        assert_settled(&fixture.data, "stopped", ANSWER, Some((12, 3)));
        bounded(&mut peer.task).await.unwrap();
        fixture.reopen().await;
    }
}

#[tokio::test]
async fn unauthorized_model_failure_exits_nonzero_without_printing_or_confirming_a_reply() {
    let mut peer = Peer::new(Response::Unauthorized).await;
    let fixture = Fixture::new(&peer);
    let mut process = fixture.spawn(Some("request rejected by fixture"), Logging::Quiet);
    let output = process.finish().await;
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("fixture unauthorized"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.stdout, b"\n",
        "failure must not print any unconfirmed model text"
    );
    assert_settled(&fixture.data, "failed", "", None);
    bounded(&mut peer.task).await.unwrap();
    fixture.reopen().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn ctrl_c_stops_the_running_turn_and_releases_unconfirmed_stream_and_database_lock() {
    let mut peer = Peer::new(Response::Held).await;
    let fixture = Fixture::new(&peer);
    let mut process = fixture.spawn(Some("cancel real partial stream"), Logging::Quiet);
    bounded(&mut peer.delivered).await.unwrap();
    let connection = fixture.database();
    assert_eq!(
        connection
            .query_row(
                "SELECT count(*) FROM turns WHERE state_kind='running'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT count(*) FROM items, json_each(items.body,'$.content') AS content WHERE items.kind='message' AND json_extract(content.value,'$.kind')='text' AND json_extract(content.value,'$.text') LIKE ?1",
                [format!("%{TEMPORARY}%")],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    drop(connection);
    let status = Command::new("kill")
        .args(["-INT", &process.child.id().unwrap().to_string()])
        .status()
        .await
        .unwrap();
    assert!(status.success());
    let output = process.finish().await;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cancelled"));
    assert!(
        output.stdout.is_empty(),
        "temporary streamed text must never reach stdout"
    );
    assert_settled(&fixture.data, "cancelled", "", None);
    bounded(&mut peer.task).await.unwrap();
    fixture.reopen().await;
}

#[tokio::test]
async fn omitted_prompt_reads_only_one_stdin_line_and_closes_cleanly() {
    let mut peer = Peer::new(Response::Success).await;
    let fixture = Fixture::new(&peer);
    let mut process = fixture.spawn(None, Logging::Quiet);
    let mut stdin = process.child.stdin.take().unwrap();
    stdin
        .write_all(b"first stdin line\nsecond stdin line\n")
        .await
        .unwrap();
    stdin.shutdown().await.unwrap();
    let output = process.finish().await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{ANSWER}\n")
    );
    let request = bounded(&mut peer.request).await.unwrap().to_string();
    assert!(request.contains("first stdin line"));
    assert!(!request.contains("second stdin line"));
    assert_settled(&fixture.data, "stopped", ANSWER, Some((12, 3)));
    bounded(&mut peer.task).await.unwrap();
    fixture.reopen().await;
}
