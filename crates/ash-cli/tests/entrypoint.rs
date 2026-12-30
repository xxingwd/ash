use std::process::Command;

#[test]
fn no_subcommand_prints_root_help_without_loading_data_directory() {
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("not-a-directory");
    std::fs::write(&data, "fixture").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_ash"))
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("NO_COLOR", "1")
        .arg("--data-dir")
        .arg(&data)
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("Usage: ash [OPTIONS] [COMMAND]"), "{help}");
}

#[test]
fn run_requires_configuration_before_creating_a_data_directory() {
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("new");
    let output = Command::new(env!("CARGO_BIN_EXE_ash"))
        .current_dir(home.path())
        .arg("--data-dir")
        .arg(&data)
        .args(["run", "hello"])
        .output()
        .unwrap();

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("model.yaml"));
    assert!(!data.exists());
}

#[tokio::test]
async fn web_opens_item_catalog_on_a_new_directory_and_after_restart() {
    use futures::{SinkExt, StreamExt};
    use serde_json::{json, Value};
    use std::{process::Stdio, time::Duration};
    use tokio::{
        io::{AsyncBufReadExt, BufReader},
        process::Command,
    };

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("model.yaml"), "providers:\n  test:\n    api_key: fixture\n    models:\n      model: {protocol: openai, context_window: 8192}\n").unwrap();
    for _ in 0..2 {
        tokio::time::timeout(Duration::from_secs(15), async {
            let mut child = Command::new(env!("CARGO_BIN_EXE_ash"))
                .arg("--data-dir")
                .arg(dir.path())
                .args(["web", "--host", "127.0.0.1", "--port", "0"])
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let line = lines.next_line().await.unwrap().unwrap();
            let address = line.strip_prefix("Ash web interface: http://").unwrap();
            let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{address}/rpc"))
                .await
                .unwrap();
            for (id, method, params) in [
                (1, "initialize", json!({"protocol_version":25})),
                (2, "model/defaults", json!({})),
                (3, "watch/open", json!({"kind":"catalog"})),
            ] {
                let call = json!({"jsonrpc":"2.0","method":method,"id":id,"params":params});
                socket.send(call.to_string().into()).await.unwrap();
                let frame = socket.next().await.unwrap().unwrap();
                let reply: Value = serde_json::from_slice(&frame.into_data()).unwrap();
                assert_eq!(reply["id"], id);
                let result = reply.get("result").unwrap_or_else(|| panic!("{reply}"));
                if method == "initialize" {
                    assert_eq!(result["protocol_version"], 25);
                } else if method == "model/defaults" {
                    assert_eq!(result["model"], "test/model");
                } else {
                    assert!(result["watch_id"].is_string());
                    assert_eq!(result["sessions"], json!([]));
                }
            }
            socket.close(None).await.unwrap();
            child.kill().await.unwrap();
        })
        .await
        .unwrap();
    }
}
