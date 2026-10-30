//! Kill a real host after claim, after an external tool effect, and after Output commit.
use ash_app::{App, AppConfig, Models};
use ash_core::{MessageId, MessageResult, ModelClient, Role, SessionId};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
#[tokio::test]
async fn killing_after_claim_does_not_spawn_or_replay() {
    let observed = kill_window("claim").await;
    assert!(observed.marker.is_none(), "model must not run before spawn");
    assert_eq!(observed.outputs, 0);
    assert_eq!(observed.result, Some(MessageResult::Interrupted));
    assert!(!observed.pending);
    assert_eq!(observed.usage_input, 0);
    assert!(!observed.dispatch_enabled);
    assert_eq!(observed.replay_calls, 0);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn killing_after_external_effect_keeps_the_effect_and_does_not_commit() {
    let observed = kill_window("effect").await;
    assert_eq!(observed.marker.as_deref(), Some("effect"));
    assert_eq!(observed.outputs, 0);
    assert_eq!(observed.result, Some(MessageResult::Interrupted));
    assert!(!observed.pending);
    assert!(!observed.dispatch_enabled);
    assert_eq!(observed.replay_calls, 0);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn killing_after_output_commit_keeps_usage_and_does_not_replay() {
    let observed = kill_window("commit").await;
    assert_eq!(observed.marker.as_deref(), Some("commit"));
    assert_eq!(observed.outputs, 1);
    assert_eq!(observed.result, Some(MessageResult::Interrupted));
    assert!(!observed.pending);
    assert_eq!(observed.usage_input, 4);
    assert!(!observed.dispatch_enabled);
    assert_eq!(observed.replay_calls, 0);
}

struct Observed {
    marker: Option<String>,
    outputs: usize,
    result: Option<MessageResult>,
    pending: bool,
    usage_input: u64,
    dispatch_enabled: bool,
    replay_calls: usize,
}

async fn kill_window(mode: &str) -> Observed {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let work = root.path().join("work");
    let ready = root.path().join("ready");
    let marker = root.path().join("marker");
    fs::create_dir_all(&work).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_fault_fixture"))
        .env("ASH_FAULT_DATA", &data)
        .env("ASH_FAULT_WORK", &work)
        .env("ASH_FAULT_MODE", mode)
        .env("ASH_FAULT_MARKER", &marker)
        .env("ASH_FAULT_READY", &ready)
        .env(
            "ASH_FAULT_AT",
            if mode == "claim" { "after_claim" } else { "" },
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let line = tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        line
    })
    .await
    .unwrap();
    let identity: serde_json::Value = serde_json::from_str(line.trim()).unwrap_or_else(|_| {
        let _ = child.kill();
        panic!("fixture did not identify the session: {line}");
    });
    let session: SessionId = identity["session_id"].as_str().unwrap().parse().unwrap();
    let entry: MessageId = identity["message_id"].as_str().unwrap().parse().unwrap();
    match mode {
        "claim" => wait_for_file(&ready),
        "effect" => wait_for_file(&marker),
        "commit" => wait_for_output(&data),
        _ => unreachable!(),
    }
    let descendants = descendants(child.id());
    let _ = Command::new("kill")
        .args(["-KILL", &child.id().to_string()])
        .status();
    for pid in descendants {
        let _ = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status();
    }
    let status = tokio::time::timeout(Duration::from_secs(5), async { child.wait() })
        .await
        .expect("killed fixture did not exit")
        .unwrap();
    assert!(!status.success());
    let replay = std::sync::Arc::new(ArcCalls::default());
    let app = App::open(
        AppConfig {
            data_dir: data,
            ..Default::default()
        },
        models(replay.clone()),
    )
    .await
    .unwrap();
    let view = app.session(session).await.unwrap();
    app.resume(session).await.unwrap();
    app.drain(session).await.unwrap();
    let after = app.session(session).await.unwrap();
    let history = app.read_session(session).await.unwrap();
    let observed = Observed {
        marker: fs::read_to_string(&marker).ok(),
        outputs: history
            .messages
            .iter()
            .filter(|view| {
                view.role() == Role::Assistant
                    && view.parts.iter().any(|part| {
                        !matches!(
                            part.body,
                            ash_core::PartBody::Context { .. }
                                | ash_core::PartBody::ContextBaseline { .. }
                        )
                    })
            })
            .count(),
        result: view.last_result,
        pending: app.message(entry).await.unwrap().is_pending(),
        usage_input: view.usage.input_tokens,
        dispatch_enabled: after.dispatch_enabled,
        replay_calls: replay.calls(),
    };
    app.shutdown().await.unwrap();
    if observed.result.is_none() {
        let mut error = String::new();
        let _ = BufReader::new(stderr).read_line(&mut error);
        panic!("fixture left no turn result: {error}");
    }
    observed
}

fn wait_for_file(path: &Path) {
    let start = Instant::now();
    while !path.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out waiting for {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_output(data: &Path) {
    let start = Instant::now();
    let database = data.join("ash.sqlite3");
    while output_count(&database) == 0 {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out waiting for a committed Output"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn output_count(database: &Path) -> i64 {
    let Ok(connection) = rusqlite::Connection::open(database) else {
        return 0;
    };
    connection
        .query_row(
            "SELECT count(DISTINCT p.message_id) FROM message_parts p JOIN messages m ON m.id=p.message_id WHERE m.role='assistant' AND p.kind NOT IN ('context','context_baseline')",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0)
}

fn descendants(root: u32) -> Vec<u32> {
    let mut found = Vec::new();
    let mut pending = vec![root];
    while let Some(parent) = pending.pop() {
        let Ok(entries) = fs::read_dir("/proc") else {
            break;
        };
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            let Some(command_end) = stat.rfind(')') else {
                continue;
            };
            let mut fields = stat[command_end + 1..].split_whitespace();
            let _state = fields.next();
            let Some(ppid) = fields.next().and_then(|value| value.parse::<u32>().ok()) else {
                continue;
            };
            if ppid == parent && pid != root {
                found.push(pid);
                pending.push(pid);
            }
        }
    }
    found
}

#[derive(Default)]
struct ArcCalls(std::sync::atomic::AtomicUsize);
impl ArcCalls {
    fn calls(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}
impl ModelClient for ArcCalls {
    fn stream(
        &self,
        _: ash_core::ModelRequest,
    ) -> Result<ash_core::ModelStream, ash_core::ProtocolError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Box::pin(futures::stream::pending()))
    }
}
fn models(client: std::sync::Arc<ArcCalls>) -> std::sync::Arc<Models> {
    std::sync::Arc::new(
        Models::from_config(
            serde_json::from_value(serde_json::json!({
                "providers": { "p": { "api_key": "test", "models": { "m": { "protocol": "openai", "context_window": 200000 } } } }
            }))
            .unwrap(),
        )
        .unwrap()
        .with_client("p/m", client)
        .unwrap(),
    )
}
