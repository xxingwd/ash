#![cfg(target_os = "linux")]
//! Native Linux PTY through the JSON-RPC and terminal WebSocket resources.
use ash_app::{App, AppConfig, Models};
use ash_core::{ProjectId, TerminalId};
use futures::{FutureExt, SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    future::Future, net::SocketAddr, panic::AssertUnwindSafe, path::Path, sync::Arc, time::Duration,
};
use tokio::{net::TcpListener, time::timeout};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Error, Message},
    MaybeTlsStream, WebSocketStream,
};

const DEADLINE: Duration = Duration::from_secs(5);
type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

async fn within<T>(operation: impl Future<Output = T>) -> T {
    timeout(DEADLINE, operation)
        .await
        .expect("terminal protocol timed out")
}

async fn send_json(socket: &mut Socket, value: Value) {
    within(socket.send(Message::Text(value.to_string().into())))
        .await
        .unwrap();
}

async fn rpc(socket: &mut Socket, method: &str, params: Value) -> Value {
    send_json(
        socket,
        json!({"jsonrpc": "2.0", "id": method, "method": method, "params": params}),
    )
    .await;
    within(async {
        while let Some(message) = socket.next().await {
            if let Message::Text(text) = message.unwrap() {
                let packet: Value = serde_json::from_str(&text).unwrap();
                if packet["id"] == method {
                    return packet
                        .get("result")
                        .unwrap_or_else(|| panic!("{method}: {packet}"))
                        .clone();
                }
            }
        }
        panic!("RPC socket ended while waiting for {method}");
    })
    .await
}

fn terminal_url(address: SocketAddr, project: ProjectId, id: TerminalId) -> String {
    format!("ws://{address}/api/workspace/terminal?project_id={project}&terminal_id={id}")
}

async fn next_message(socket: &mut Socket) -> Message {
    loop {
        match socket.next().await.expect("terminal socket ended").unwrap() {
            Message::Ping(_) | Message::Pong(_) => continue,
            message => return message,
        }
    }
}

async fn expect_control(socket: &mut Socket, expected: Value) {
    let message = within(next_message(socket)).await;
    let Message::Text(text) = message else {
        panic!("expected {expected}, received {message:?}");
    };
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), expected);
}

async fn resize(socket: &mut Socket, cols: u16, rows: u16) {
    send_json(
        socket,
        json!({"type": "resize", "cols": cols, "rows": rows}),
    )
    .await;
}

async fn attach(url: &str, cols: u16, rows: u16) -> Socket {
    let (mut socket, _) = within(connect_async(url)).await.unwrap();
    resize(&mut socket, cols, rows).await;
    expect_control(&mut socket, json!({"type": "ready"})).await;
    expect_control(
        &mut socket,
        json!({"type": "size", "cols": cols, "rows": rows}),
    )
    .await;
    socket
}

async fn assert_not_found(url: &str) {
    let error = within(connect_async(url)).await.unwrap_err();
    assert!(
        matches!(&error, Error::Http(response) if response.status() == 404),
        "{error:?}"
    );
}

async fn send_input(socket: &mut Socket, command: &str) {
    within(socket.send(Message::Binary(command.as_bytes().to_vec().into())))
        .await
        .unwrap();
}

async fn acknowledge(socket: &mut Socket, bytes: usize) {
    assert!(bytes > 0, "empty binary terminal frame");
    send_json(socket, json!({"type": "ack", "bytes": bytes})).await;
}

async fn wait_output(socket: &mut Socket, expected: &[&str]) -> Vec<u8> {
    let mut output = Vec::new();
    let result = timeout(DEADLINE, async {
        loop {
            match next_message(socket).await {
                Message::Binary(bytes) => {
                    output.extend_from_slice(&bytes);
                    acknowledge(socket, bytes.len()).await;
                    let text = String::from_utf8_lossy(&output);
                    if expected.iter().all(|marker| text.contains(marker)) {
                        return;
                    }
                }
                message => panic!("unexpected frame before {expected:?}: {message:?}"),
            }
        }
    })
    .await;
    assert!(
        result.is_ok(),
        "missing {expected:?}; output tail: {:?}",
        String::from_utf8_lossy(&output[output.len().saturating_sub(768)..])
    );
    output
}

async fn wait_closed(socket: &mut Socket) {
    within(async {
        loop {
            match next_message(socket).await {
                Message::Binary(bytes) => acknowledge(socket, bytes.len()).await,
                Message::Text(text) => {
                    assert_eq!(
                        serde_json::from_str::<Value>(&text).unwrap(),
                        json!({"type": "detached"})
                    );
                    assert!(matches!(next_message(socket).await, Message::Close(_)));
                    return;
                }
                message => panic!("expected detached before close, received {message:?}"),
            }
        }
    })
    .await;
}

async fn open_app(directory: &Path) -> Arc<App> {
    let models = Models::from_config(
        serde_json::from_value(json!({
            "providers": {"fixture": {"models": {"test": {"protocol": "openai", "context_window": 131072}}}}
        }))
        .unwrap(),
    )
    .unwrap();
    Arc::new(
        App::open(
            AppConfig {
                data_dir: directory.join("data"),
                ..Default::default()
            },
            Arc::new(models),
        )
        .await
        .unwrap(),
    )
}

async fn open_rpc(address: SocketAddr) -> Socket {
    let (mut socket, _) = within(connect_async(format!("ws://{address}/rpc")))
        .await
        .unwrap();
    rpc(&mut socket, "initialize", json!({"protocol_version": 23})).await;
    socket
}

async fn slow_attachment_does_not_block_live_terminal(
    address: SocketAddr,
    rpc_socket: &mut Socket,
    project: ProjectId,
) {
    const CHUNK: usize = 8 * 1024;
    const WINDOW: usize = 64 * 1024;
    let id = TerminalId::new();
    let params = json!({"project_id": project, "terminal_id": id});
    let url = terminal_url(address, project, id);
    let terminal = rpc(rpc_socket, "terminal/create", params.clone()).await;
    let mut fast = attach(&url, 100, 30).await;
    send_input(
        &mut fast,
        "ASH_T_FLOOD=kept; printf 'FLOOD_%s\\n' \"$ASH_T_FLOOD\"\n",
    )
    .await;
    wait_output(&mut fast, &["FLOOD_kept"]).await;

    // Seed more than an ACK window of retained history without depending on one
    // particular grouping of PTY reads or live projections.
    for batch in 0..8 {
        send_input(&mut fast, &format!(
            "i=0; while [ \"$i\" -lt 120 ]; do printf '%02d-%03d %080d\\n' {batch} \"$i\" \"$i\"; i=$((i+1)); done; printf 'BATCH_%s\\n' {batch}\n"
        )).await;
        wait_output(&mut fast, &[&format!("BATCH_{batch}")]).await;
    }

    let mut slow = attach(&url, 100, 30).await;
    // The snapshot alone fills the window. Read frames but intentionally send no ACK.
    let mut unacked = within(async {
        let mut bytes_received = 0;
        while bytes_received <= WINDOW - CHUNK {
            let Message::Binary(bytes) = next_message(&mut slow).await else {
                panic!("stalled viewer closed before receiving its output window");
            };
            assert!((1..=CHUNK).contains(&bytes.len()));
            bytes_received += bytes.len();
        }
        bytes_received
    })
    .await;

    // The other viewer still receives new output, even though the slow one has
    // not acknowledged any bytes or closed its side of the socket.
    send_input(&mut fast, "i=0; while [ \"$i\" -lt 160 ]; do printf '%090d\\n' \"$i\"; i=$((i+1)); done; printf 'AFTER_FLOOD_%s\\n' \"$ASH_T_FLOOD\"\n").await;
    wait_output(&mut fast, &["AFTER_FLOOD_kept"]).await;
    timeout(Duration::from_secs(15), async {
        loop {
            match next_message(&mut slow).await {
                Message::Binary(bytes) => {
                    assert!((1..=CHUNK).contains(&bytes.len()));
                    unacked += bytes.len();
                    assert!(unacked <= WINDOW, "stalled viewer exceeded its ACK window");
                }
                Message::Close(_) => break,
                message => panic!("unexpected control on stalled viewer: {message:?}"),
            }
        }
    })
    .await
    .expect("stalled viewer did not close");
    assert_eq!(
        rpc(rpc_socket, "terminal/list", json!({"project_id": project})).await,
        json!([terminal])
    );

    let mut recovered = attach(&url, 100, 30).await;
    wait_output(&mut recovered, &["AFTER_FLOOD_kept"]).await;
    send_input(
        &mut recovered,
        "printf 'RECOVERED_%s\\n' \"$ASH_T_FLOOD\"\n",
    )
    .await;
    wait_output(&mut recovered, &["RECOVERED_kept"]).await;
    rpc(rpc_socket, "terminal/stop", params).await;
    wait_closed(&mut recovered).await;
}

async fn exercise_terminal_protocol(
    app: &App,
    address: SocketAddr,
    directory: &Path,
) -> (ProjectId, TerminalId) {
    let mut rpc_socket = open_rpc(address).await;
    let workspace = directory.join("workspace");
    let other_workspace = directory.join("other");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&other_workspace).unwrap();
    let project: ProjectId = serde_json::from_value(
        rpc(
            &mut rpc_socket,
            "project/create",
            json!({"directory": workspace, "name": "Terminal protocol"}),
        )
        .await["id"]
            .clone(),
    )
    .unwrap();
    let other: ProjectId = serde_json::from_value(
        rpc(
            &mut rpc_socket,
            "project/create",
            json!({"directory": other_workspace, "name": "Other project"}),
        )
        .await["id"]
            .clone(),
    )
    .unwrap();
    let id = TerminalId::new();
    let project_params = json!({"project_id": project});
    let terminal_params = json!({"project_id": project, "terminal_id": id});
    let url = terminal_url(address, project, id);

    assert_eq!(
        rpc(&mut rpc_socket, "terminal/list", project_params.clone()).await,
        json!([])
    );
    assert_not_found(&url).await;
    let terminal = rpc(&mut rpc_socket, "terminal/create", terminal_params.clone()).await;
    assert_eq!(terminal["id"], json!(id));
    assert_eq!(terminal["project_id"], json!(project));
    assert_eq!(
        rpc(&mut rpc_socket, "terminal/create", terminal_params.clone()).await,
        terminal
    );
    assert_eq!(
        rpc(
            &mut rpc_socket,
            "terminal/list",
            json!({"project_id": other})
        )
        .await,
        json!([])
    );
    assert_not_found(&terminal_url(address, other, id)).await;

    let mut socket = attach(&url, 100, 30).await;
    send_input(
        &mut socket,
        "printf '\\nSIZE_%s\\n' \"$(/bin/stty size)\"; printf 'CWD_%s\\nSHELL_%s\\n' \"$PWD\" \"$0\"\n",
    )
    .await;
    wait_output(
        &mut socket,
        &[
            "SIZE_30 100",
            &format!("CWD_{}", workspace.display()),
            "SHELL_/bin/sh",
        ],
    )
    .await;
    resize(&mut socket, 90, 25).await;
    // Output already queued at the preceding size can still arrive before the resize.
    within(async {
        loop {
            match next_message(&mut socket).await {
                Message::Binary(bytes) => acknowledge(&mut socket, bytes.len()).await,
                Message::Text(text) => {
                    assert_eq!(
                        serde_json::from_str::<Value>(&text).unwrap(),
                        json!({"type": "size", "cols": 90, "rows": 25})
                    );
                    break;
                }
                message => panic!("expected resize result, received {message:?}"),
            }
        }
    })
    .await;
    send_input(
        &mut socket,
        "printf '\\nRESIZED_%s\\n' \"$(/bin/stty size)\"\n",
    )
    .await;
    wait_output(&mut socket, &["RESIZED_25 90"]).await;

    // The first marker scrolls off screen, but remains within the retained history.
    send_input(&mut socket, "ASH_T_TOKEN=kept; printf '\\033[31mEARLY_%s\\033[0m\\n' '界'; i=0; while [ \"$i\" -lt 80 ]; do printf 'row %s\\n' \"$i\"; i=$((i+1)); done; printf 'LATEST_%s\\n' \"$ASH_T_TOKEN\"\n").await;
    let output = wait_output(&mut socket, &["EARLY_界", "LATEST_kept"]).await;
    assert!(
        output.windows(2).any(|bytes| bytes == b"\x1b["),
        "expected VT controls"
    );
    within(socket.close(None)).await.unwrap();
    drop(socket);
    assert_eq!(
        rpc(&mut rpc_socket, "terminal/list", project_params.clone()).await,
        json!([terminal])
    );

    let mut socket = attach(&url, 90, 25).await;
    wait_output(&mut socket, &["EARLY_界", "LATEST_kept"]).await;
    send_input(&mut socket, "printf 'RECONNECT_%s\\n' \"$ASH_T_TOKEN\"\n").await;
    wait_output(&mut socket, &["RECONNECT_kept"]).await;

    rpc(&mut rpc_socket, "terminal/stop", terminal_params.clone()).await;
    wait_closed(&mut socket).await;
    assert_eq!(
        rpc(&mut rpc_socket, "terminal/list", project_params.clone()).await,
        json!([])
    );
    assert_not_found(&url).await;
    rpc(&mut rpc_socket, "terminal/stop", terminal_params).await;

    slow_attachment_does_not_block_live_terminal(address, &mut rpc_socket, project).await;

    let id = TerminalId::new();
    let url = terminal_url(address, project, id);
    rpc(
        &mut rpc_socket,
        "terminal/create",
        json!({"project_id": project, "terminal_id": id}),
    )
    .await;
    let mut socket = attach(&url, 100, 30).await;
    send_input(&mut socket, "exit\n").await;
    wait_closed(&mut socket).await;
    assert_eq!(
        rpc(&mut rpc_socket, "terminal/list", project_params).await,
        json!([])
    );

    let id = TerminalId::new();
    rpc(
        &mut rpc_socket,
        "terminal/create",
        json!({"project_id": project, "terminal_id": id}),
    )
    .await;
    let mut socket = attach(&terminal_url(address, project, id), 100, 30).await;
    send_input(&mut socket, r#"printf '%s' "$$" > "$HOME/shell-pid"; /bin/sh -c 'printf "%s" "$$" > "$HOME/job-pid"; exec /bin/sleep 60'
"#).await;
    let (shell, job) = within(async {
        loop {
            if let (Ok(shell), Ok(job)) = (
                std::fs::read_to_string(directory.join("shell-pid")),
                std::fs::read_to_string(directory.join("job-pid")),
            ) {
                if let Ok(command) = std::fs::read_to_string(format!("/proc/{job}/comm")) {
                    if command.trim() == "sleep" {
                        break (shell, job);
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    within(app.shutdown()).await.unwrap();
    wait_closed(&mut socket).await;
    assert!(
        !Path::new(&format!("/proc/{shell}")).exists(),
        "shutdown must reap the shell"
    );
    // A killed foreground job may remain briefly as an orphaned zombie.
    let job_state = std::fs::read_to_string(format!("/proc/{job}/stat"));
    if let Ok(stat) = job_state {
        assert_eq!(
            stat.rsplit_once(") ").unwrap().1.as_bytes()[0],
            b'Z',
            "foreground job still running: {stat}"
        );
    }
    (project, id)
}

async fn serve(app: Arc<App>) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router =
        ash_web::authenticated_embedded_model_router(app, Default::default(), |_| true).unwrap();
    let served = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (address, served)
}

#[tokio::test]
async fn terminal_rpc_and_websocket_preserve_an_isolated_shell_until_exit_or_stop() {
    let directory = tempfile::tempdir().unwrap();
    let empty_path = directory.path().join("bin");
    std::fs::create_dir(&empty_path).unwrap();
    // This integration binary owns a single test process. Neither the host nor
    // its shell can find a host multiplexer or load user startup files.
    std::os::unix::fs::symlink("/bin/bash", empty_path.join("bash")).unwrap();
    std::env::set_var("PATH", &empty_path);
    std::env::set_var("HOME", directory.path());
    std::env::set_var("SHELL", directory.path().join("not-a-shell"));
    std::env::set_var("ASH_PROJECT_TERMINAL_SHELL", "/bin/sh");
    std::env::set_var("ENV", "/dev/null");
    std::env::set_var("BASH_ENV", "/dev/null");
    let app = open_app(directory.path()).await;
    let (address, served) = serve(app.clone()).await;
    let result = AssertUnwindSafe(exercise_terminal_protocol(&app, address, directory.path()))
        .catch_unwind()
        .await;
    let shutdown = within(app.shutdown()).await;
    served.abort();
    let _ = served.await;
    drop(app);
    let (project, id) = result.unwrap_or_else(|payload| std::panic::resume_unwind(payload));
    shutdown.unwrap();

    std::env::remove_var("ASH_PROJECT_TERMINAL_SHELL");
    let restarted = open_app(directory.path()).await;
    let (address, served) = serve(restarted.clone()).await;
    let mut socket = open_rpc(address).await;
    assert_eq!(
        rpc(&mut socket, "terminal/list", json!({"project_id": project})).await,
        json!([])
    );
    assert_not_found(&terminal_url(address, project, id)).await;

    let id = TerminalId::new();
    let params = json!({"project_id": project, "terminal_id": id});
    rpc(&mut socket, "terminal/create", params.clone()).await;
    let mut terminal = attach(&terminal_url(address, project, id), 100, 30).await;
    send_input(
        &mut terminal,
        "test -n \"$BASH_VERSION\" && printf 'DEFAULT_%s\\n' \"$0\"\n",
    )
    .await;
    wait_output(&mut terminal, &["DEFAULT_/bin/bash"]).await;
    rpc(&mut socket, "terminal/stop", params).await;
    wait_closed(&mut terminal).await;
    within(restarted.shutdown()).await.unwrap();
    served.abort();
}
