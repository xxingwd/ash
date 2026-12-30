use ash_app::{AppConfig, ToolMode};
use ash_web::{Listen, Server};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{future::Future, time::Duration};
use tokio::sync::oneshot;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message},
    MaybeTlsStream, WebSocketStream,
};

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("web lifecycle made no progress")
}

async fn rpc(socket: &mut Socket, method: &str, params: Value) -> Value {
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    within(socket.send(Message::Text(request.to_string().into())))
        .await
        .unwrap();
    let reply = within(socket.next()).await.unwrap().unwrap();
    let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
    reply
        .get("result")
        .unwrap_or_else(|| panic!("{reply}"))
        .clone()
}

#[tokio::test]
async fn a_busy_port_leaves_the_data_directory_untouched() {
    let data = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = AppConfig {
        data_dir: data.path().join("new"),
        ..Default::default()
    };
    let listen = Listen::Network(listener.local_addr().unwrap());
    let result = Server::bind(config.clone(), ToolMode::CodeModeOnly, listen).await;
    assert!(result.is_err());
    assert!(!config.data_dir.exists());
}

#[tokio::test]
async fn desktop_and_proxied_clients_share_one_service_and_close_on_host_shutdown() {
    let data = tempfile::tempdir().unwrap();
    let config = AppConfig {
        data_dir: data.path().into(),
        ..Default::default()
    };
    let project = tempfile::tempdir().unwrap();
    let host = "ash.example.test";
    let listen = || Listen::Loopback {
        port: 0,
        proxy_host: Some(host.parse().unwrap()),
    };
    let service = Server::bind(config.clone(), ToolMode::CodeModeOnly, listen())
        .await
        .unwrap();
    let model_path = data.path().join("model.yaml");
    let initial = std::fs::read_to_string(&model_path).unwrap();
    assert!(initial.contains("setup:"));
    let addr = service.address();
    let (stop, stopping) = oneshot::channel();
    let server = tokio::spawn(service.serve(async { stopping.await.unwrap() }));

    let health = format!("http://{addr}/api/health");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    for (header, expected) in [
        (addr.to_string().as_str(), 200),
        (host, 200),
        ("other.test", 403),
    ] {
        let status = within(http.get(&health).header("Host", header).send())
            .await
            .unwrap()
            .status();
        assert_eq!(status.as_u16(), expected, "{header}");
    }

    let url = format!("ws://{addr}/rpc");
    let (mut desktop, _) = within(connect_async(&url)).await.unwrap();
    let mut proxied = url.into_client_request().unwrap();
    proxied.headers_mut().insert("Host", host.parse().unwrap());
    proxied
        .headers_mut()
        .insert("Origin", format!("https://{host}").parse().unwrap());
    let (mut browser, _) = within(connect_async(proxied)).await.unwrap();

    let protocol = json!({"protocol_version": 25});
    let desktop_instance = rpc(&mut desktop, "initialize", protocol.clone()).await;
    let browser_instance = rpc(&mut browser, "initialize", protocol).await;
    assert_eq!(desktop_instance, browser_instance);
    let created = rpc(
        &mut desktop,
        "project/create",
        json!({"directory": project.path(), "name": "Shared"}),
    )
    .await;
    let catalog = rpc(&mut browser, "watch/open", json!({"kind": "catalog"})).await;
    assert_eq!(catalog["projects"], json!([created]));

    stop.send(()).unwrap();
    for mut socket in [desktop, browser] {
        while let Some(message) = within(socket.next()).await {
            match message {
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => {}
            }
        }
    }
    within(server).await.unwrap().unwrap();
    // Returning from serve must release the data directory, including on an immediate restart.
    let restarted = Server::bind(config, ToolMode::CodeModeOnly, listen())
        .await
        .unwrap();
    within(restarted.serve(async {})).await.unwrap();
    assert_eq!(std::fs::read_to_string(model_path).unwrap(), initial);
}
