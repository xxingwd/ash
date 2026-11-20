//! Feishu's outbound event transport. The caller owns retries and connection lifetime.

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use futures::{SinkExt, StreamExt};
use prost::Message as _;
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::time::{sleep_until, timeout, Instant};
use tokio_tungstenite::tungstenite::{protocol::WebSocketConfig, Error as WsError, Message};
use tokio_tungstenite::{connect_async_with_config, MaybeTlsStream, WebSocketStream};
use tracing::instrument::WithSubscriber;

const BOOTSTRAP_URL: &str = "https://open.feishu.cn/callback/ws/endpoint";
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_PING_INTERVAL: Duration = Duration::from_secs(120);
// Leave time to write the ACK before the platform’s three-second deadline.
const HANDLER_TIMEOUT: Duration = Duration::from_millis(2500);
const FRAGMENT_TTL: Duration = Duration::from_secs(5);
const MAX_EVENT_BYTES: usize = 2 * 1024 * 1024;
const MAX_FRAGMENT_COUNT: usize = 64;
const MAX_PENDING_EVENTS: usize = 8;
const METHOD_CONTROL: i32 = 0;
const METHOD_DATA: i32 = 1;

// Protocol sources: https://github.com/larksuite/oapi-sdk-go/tree/v3_main/ws
// pbbp2.pb.go defines the proto2 wire format; model.go defines bootstrap and ACK JSON.
#[derive(Clone, PartialEq, prost::Message)]
struct Frame {
    #[prost(uint64, required, tag = "1")]
    seq_id: u64,
    #[prost(uint64, required, tag = "2")]
    log_id: u64,
    #[prost(int32, required, tag = "3")]
    service: i32,
    #[prost(int32, required, tag = "4")]
    method: i32,
    #[prost(message, repeated, tag = "5")]
    headers: Vec<Header>,
    #[prost(string, optional, tag = "6")]
    payload_encoding: Option<String>,
    #[prost(string, optional, tag = "7")]
    payload_type: Option<String>,
    #[prost(bytes = "vec", tag = "8")]
    payload: Vec<u8>,
    #[prost(string, optional, tag = "9")]
    log_id_new: Option<String>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct Header {
    #[prost(string, required, tag = "1")]
    key: String,
    #[prost(string, required, tag = "2")]
    value: String,
}

impl Frame {
    fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|header| header.key == key)
            .map(|header| header.value.as_str())
    }

    fn add_header(&mut self, key: &str, value: impl Into<String>) {
        self.headers.push(Header {
            key: key.into(),
            value: value.into(),
        });
    }

    fn ping(service: i32) -> Self {
        let mut frame = Self {
            service,
            method: METHOD_CONTROL,
            ..Self::default()
        };
        frame.add_header("type", "ping");
        frame
    }

    fn binary_message(&self) -> Message {
        Message::Binary(self.encode_to_vec().into())
    }
}

#[derive(Deserialize)]
struct Bootstrap {
    code: i64,
    data: Option<Endpoint>,
}

#[derive(Deserialize)]
struct Endpoint {
    #[serde(rename = "URL")]
    url: String,
    #[serde(rename = "ClientConfig")]
    config: Option<ClientConfig>,
}

#[derive(Deserialize)]
struct ClientConfig {
    #[serde(rename = "PingInterval")]
    ping_interval: Option<i64>,
}

impl ClientConfig {
    fn ping_interval(&self) -> Option<Duration> {
        self.ping_interval
            .filter(|seconds| *seconds > 0)
            .map(|seconds| Duration::from_secs(seconds.min(600) as u64))
    }
}

/// Open one connection and ACK each delivered event (200 for true, 500 for false).
/// `on_event` should finish quickly; an overlong handler is cancelled to allow a retry.
pub(super) async fn listen<F, Fut>(
    client: &Client,
    app_id: &str,
    app_secret: &str,
    on_event: F,
) -> Result<()>
where
    F: FnMut(Value) -> Fut + Send,
    Fut: Future<Output = bool> + Send,
{
    let endpoint = bootstrap(client, BOOTSTRAP_URL, app_id, app_secret).await?;
    let url =
        Url::parse(&endpoint.url).map_err(|_| anyhow::anyhow!("invalid Feishu gateway URL"))?;
    ensure!(
        url.scheme() == "wss"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "invalid Feishu gateway URL"
    );
    let service = url
        .query_pairs()
        .find(|(key, _)| key == "service_id")
        .and_then(|(_, value)| value.parse::<i32>().ok())
        .context("missing or invalid Feishu gateway service_id")?;
    let ping_interval = endpoint
        .config
        .and_then(|config| config.ping_interval())
        .unwrap_or(DEFAULT_PING_INTERVAL);
    run(connect(&url).await?, service, ping_interval, on_event).await
}

async fn bootstrap(client: &Client, url: &str, app_id: &str, app_secret: &str) -> Result<Endpoint> {
    // Don't propagate external errors or text: bootstrap handles credentials and returns a signed URL.
    let response = client
        .post(url)
        .header("locale", "zh")
        .json(&serde_json::json!({"AppID": app_id, "AppSecret": app_secret}))
        .timeout(IO_TIMEOUT)
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Feishu gateway bootstrap request failed"))?;
    ensure!(
        response.status().is_success(),
        "Feishu gateway bootstrap returned HTTP {}",
        response.status().as_u16()
    );
    let response: Bootstrap = crate::channels::response_json(response)
        .await
        .map_err(anyhow::Error::msg)?;
    ensure!(
        response.code == 0,
        "Feishu gateway bootstrap rejected credentials or connection (code {})",
        response.code
    );
    response
        .data
        .context("Feishu gateway bootstrap omitted endpoint")
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn connect(url: &Url) -> Result<Socket> {
    let config = WebSocketConfig::default()
        .max_frame_size(Some(MAX_EVENT_BYTES))
        .max_message_size(Some(MAX_EVENT_BYTES));
    let result = timeout(
        IO_TIMEOUT,
        // Tungstenite's request trace includes the signed gateway URL. Ash's
        // log-to-tracing bridge must not forward that handshake to the subscriber.
        connect_async_with_config(url.as_str(), Some(config), false)
            .with_subscriber(tracing::Dispatch::none()),
    )
    .await
    .context("Feishu gateway connection timed out")?;
    match result {
        Ok((socket, _)) => Ok(socket),
        Err(WsError::Http(response)) => {
            // The handshake error can contain the signed URL or arbitrary remote headers/body.
            let code = response
                .headers()
                .get("handshake-status")
                .and_then(|value| value.to_str().ok()?.parse::<u16>().ok())
                .unwrap_or_else(|| response.status().as_u16());
            bail!("Feishu gateway handshake rejected (status {code})")
        }
        Err(_) => bail!("Feishu gateway connection failed"),
    }
}

async fn run<F, Fut>(
    mut socket: Socket,
    service: i32,
    mut ping_interval: Duration,
    mut on_event: F,
) -> Result<()>
where
    F: FnMut(Value) -> Fut + Send,
    Fut: Future<Output = bool> + Send,
{
    let ping = Frame::ping(service).binary_message();
    let mut next_ping = Instant::now();
    let mut last_read = next_ping;
    let mut fragments = Fragments::default();
    loop {
        let message = tokio::select! {
            biased;
            // Like the Go SDK, any inbound frame proves the connection is still alive.
            _ = sleep_until(last_read + ping_interval * 2 + Duration::from_secs(5)) => {
                bail!("Feishu gateway heartbeat timed out");
            }
            _ = sleep_until(next_ping) => {
                send(&mut socket, ping.clone()).await?;
                next_ping = Instant::now() + ping_interval;
                continue;
            }
            message = socket.next() => message,
        };
        last_read = Instant::now();
        match message {
            Some(Ok(Message::Binary(bytes))) => {
                let Ok(mut frame) = Frame::decode(bytes) else {
                    tracing::warn!("invalid Feishu gateway protobuf frame");
                    continue;
                };
                match (frame.method, frame.header("type")) {
                    (METHOD_CONTROL, Some("pong")) if !frame.payload.is_empty() => {
                        let interval = serde_json::from_slice::<ClientConfig>(&frame.payload)
                            .ok()
                            .and_then(|config| config.ping_interval());
                        if let Some(interval) = interval.filter(|value| *value != ping_interval) {
                            ping_interval = interval;
                            next_ping = last_read + ping_interval;
                        }
                    }
                    (METHOD_DATA, Some("event")) => {
                        if let Some(ack) =
                            event_ack(&mut frame, &mut fragments, &mut on_event).await
                        {
                            send(&mut socket, ack).await?;
                        }
                    }
                    _ => {}
                }
            }
            Some(Ok(Message::Ping(_))) => {
                // Tungstenite has already queued the matching RFC 6455 Pong.
                timeout(IO_TIMEOUT, socket.flush())
                    .await
                    .context("Feishu gateway pong timed out")?
                    .map_err(|_| anyhow::anyhow!("Feishu gateway pong failed"))?;
            }
            Some(Ok(Message::Close(_))) => {
                let _ = timeout(IO_TIMEOUT, socket.flush()).await;
                return Ok(());
            }
            None => return Ok(()),
            Some(Ok(_)) => {}
            Some(Err(_)) => bail!("Feishu gateway read failed"),
        }
    }
}

async fn send(socket: &mut Socket, message: Message) -> Result<()> {
    timeout(IO_TIMEOUT, socket.send(message))
        .await
        .context("Feishu gateway write timed out")?
        .map_err(|_| anyhow::anyhow!("Feishu gateway write failed"))
}

async fn event_ack<F, Fut>(
    frame: &mut Frame,
    fragments: &mut Fragments,
    on_event: &mut F,
) -> Option<Message>
where
    F: FnMut(Value) -> Fut,
    Fut: Future<Output = bool>,
{
    let started = Instant::now();
    let ok = match fragments.take_payload(frame, started) {
        Ok(None) => return None,
        Ok(Some(payload)) => match serde_json::from_slice::<Value>(&payload) {
            Ok(event) => timeout(HANDLER_TIMEOUT, on_event(event))
                .await
                .unwrap_or(false),
            Err(_) => {
                tracing::warn!("invalid Feishu gateway event JSON");
                false
            }
        },
        Err(error) => {
            tracing::warn!(%error, "invalid Feishu gateway event fragments");
            false
        }
    };
    frame.add_header("biz_rt", started.elapsed().as_millis().to_string());
    // Echo the frame that completed the message, including its routing and correlation headers.
    frame.payload = if ok {
        br#"{"code":200,"headers":null,"data":null}"#.to_vec()
    } else {
        br#"{"code":500,"headers":null,"data":null}"#.to_vec()
    };
    Some(frame.binary_message())
}

#[derive(Default)]
struct Fragments {
    pending: HashMap<String, PartialEvent>,
}

struct PartialEvent {
    expires: Instant,
    parts: Vec<Option<Vec<u8>>>,
    bytes: usize,
}

impl Fragments {
    fn take_payload(&mut self, frame: &mut Frame, now: Instant) -> Result<Option<Vec<u8>>> {
        self.pending.retain(|_, parts| parts.expires > now);
        let sum = frame
            .header("sum")
            .unwrap_or("1")
            .parse::<usize>()
            .ok()
            .filter(|sum| (1..=MAX_FRAGMENT_COUNT).contains(sum))
            .context("invalid Feishu fragment count")?;
        let seq = frame
            .header("seq")
            .unwrap_or("0")
            .parse::<usize>()
            .ok()
            .filter(|seq| *seq < sum)
            .context("invalid Feishu fragment index")?;
        if sum == 1 {
            return Ok(Some(std::mem::take(&mut frame.payload)));
        }

        let id = frame
            .header("message_id")
            .filter(|id| !id.is_empty())
            .context("missing Feishu fragment message ID")?
            .to_owned();
        ensure!(
            self.pending.len() < MAX_PENDING_EVENTS || self.pending.contains_key(&id),
            "too many pending Feishu fragmented events"
        );
        let parts = self
            .pending
            .entry(id.clone())
            .or_insert_with(|| PartialEvent {
                expires: now + FRAGMENT_TTL,
                parts: vec![None; sum],
                bytes: 0,
            });
        ensure!(
            parts.parts.len() == sum,
            "inconsistent Feishu fragment count"
        );
        if parts.parts[seq].is_none() {
            if frame.payload.len() > MAX_EVENT_BYTES - parts.bytes {
                self.pending.remove(&id);
                bail!("Feishu fragmented event exceeds size limit");
            }
            parts.bytes += frame.payload.len();
            parts.parts[seq] = Some(std::mem::take(&mut frame.payload));
        }
        if parts.parts.iter().any(Option::is_none) {
            return Ok(None);
        }
        Ok(self.pending.remove(&id).map(|parts| {
            let mut payload = Vec::with_capacity(parts.bytes);
            payload.extend(parts.parts.into_iter().flatten().flatten());
            payload
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    #[test]
    fn ping_matches_official_proto2_wire_format() {
        // Required zero-valued fields must be present, not elided like proto3 scalars.
        assert_eq!(
            Frame::ping(23).encode_to_vec(),
            b"\x08\x00\x10\x00\x18\x17\x20\x00\x2a\x0c\x0a\x04type\x12\x04ping"
        );
    }

    fn event_frame(id: &str, sum: usize, seq: usize, payload: &[u8]) -> Frame {
        let mut frame = Frame {
            seq_id: 80 + seq as u64,
            log_id: 321,
            service: 23,
            method: METHOD_DATA,
            payload: payload.to_vec(),
            log_id_new: Some("new-log-id".into()),
            ..Frame::default()
        };
        frame.add_header("type", "event");
        frame.add_header("message_id", id);
        frame.add_header("trace_id", "trace-1");
        frame.add_header("sum", sum.to_string());
        frame.add_header("seq", seq.to_string());
        frame
    }

    #[test]
    fn fragment_limits_reject_oversized_payloads_and_out_of_range_indexes() {
        let mut fragments = Fragments::default();
        let now = Instant::now();
        assert!(fragments
            .take_payload(&mut event_frame("a", 2, 2, b"x"), now)
            .is_err());
        assert!(fragments
            .take_payload(&mut event_frame("b", MAX_FRAGMENT_COUNT + 1, 0, b"x"), now)
            .is_err());
        assert!(fragments
            .take_payload(
                &mut event_frame("c", 2, 0, &vec![b'x'; MAX_EVENT_BYTES]),
                now
            )
            .unwrap()
            .is_none());
        assert!(fragments
            .take_payload(&mut event_frame("c", 2, 1, b"y"), now)
            .is_err());
        assert!(fragments.pending.is_empty());
    }

    #[test]
    fn pending_fragment_entries_do_not_survive_their_ttl() {
        let mut fragments = Fragments::default();
        let now = Instant::now();
        for id in 0..MAX_PENDING_EVENTS {
            assert!(fragments
                .take_payload(&mut event_frame(&id.to_string(), 2, 0, b"old"), now)
                .unwrap()
                .is_none());
        }
        assert!(fragments
            .take_payload(&mut event_frame("extra", 2, 0, b"x"), now)
            .is_err());
        assert!(fragments
            .take_payload(&mut event_frame("0", 2, 1, b"fresh"), now + FRAGMENT_TTL)
            .unwrap()
            .is_none());
        assert_eq!(fragments.pending.len(), 1);
    }

    #[tokio::test]
    async fn bootstrap_posts_current_credentials_and_reads_official_config() {
        use axum::{http::HeaderMap, routing::post, Json, Router};

        let router = Router::new().route(
            "/callback/ws/endpoint",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(headers["locale"], "zh");
                assert_eq!(body, json!({"AppID": "cli_test", "AppSecret": "test-only"}));
                Json(json!({
                    "code": 0,
                    "data": {
                        "URL": "wss://gateway.example/events?service_id=23",
                        "ClientConfig": {"PingInterval": 90}
                    }
                }))
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/callback/ws/endpoint",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        let client = Client::builder().no_proxy().build().unwrap();
        let endpoint = bootstrap(&client, &url, "cli_test", "test-only")
            .await
            .unwrap();
        server.abort();
        assert_eq!(endpoint.url, "wss://gateway.example/events?service_id=23");
        assert_eq!(
            endpoint.config.unwrap().ping_interval(),
            Some(Duration::from_secs(90))
        );
    }

    async fn receive_frame(socket: &mut WebSocketStream<TcpStream>) -> Frame {
        let Message::Binary(bytes) = socket.next().await.unwrap().unwrap() else {
            panic!("expected binary Feishu frame");
        };
        Frame::decode(bytes).unwrap()
    }

    #[tokio::test]
    async fn gateway_exchange_dispatches_complete_envelopes_and_acks_results() {
        timeout(Duration::from_secs(5), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = Url::parse(&format!("ws://{}", listener.local_addr().unwrap())).unwrap();
            let server = async {
                let (stream, _) = listener.accept().await.unwrap();
                let mut socket = accept_async(stream).await.unwrap();
                assert_eq!(receive_frame(&mut socket).await, Frame::ping(23));

                let mut pong = Frame::ping(23);
                pong.headers[0].value = "pong".into();
                pong.payload = br#"{"PingInterval":180}"#.to_vec();
                socket.send(pong.binary_message()).await.unwrap();
                socket
                    .send(Message::Ping(b"ping".as_slice().into()))
                    .await
                    .unwrap();
                assert_eq!(
                    socket.next().await.unwrap().unwrap(),
                    Message::Pong(b"ping".as_slice().into())
                );

                let complete =
                    event_frame("abc", 2, 0, br#"{"header":{"event_id":"one"},"event":"#);
                let tail = event_frame("abc", 2, 1, br#"{"text":"hello"}}"#);
                // Send the second fragment first, and duplicate it before the first arrives.
                for frame in [&tail, &tail, &complete] {
                    socket.send(frame.binary_message()).await.unwrap();
                }
                let ack = receive_frame(&mut socket).await;
                assert_eq!(ack.seq_id, complete.seq_id);
                assert_eq!(ack.log_id, complete.log_id);
                assert_eq!(ack.log_id_new, complete.log_id_new);
                assert_eq!(ack.service, complete.service);
                assert_eq!(ack.header("message_id"), Some("abc"));
                assert_eq!(ack.header("trace_id"), Some("trace-1"));
                assert!(ack.header("biz_rt").unwrap().parse::<u64>().is_ok());
                assert_eq!(
                    serde_json::from_slice::<Value>(&ack.payload).unwrap(),
                    json!({"code": 200, "headers": null, "data": null})
                );

                let rejected =
                    event_frame("def", 1, 0, br#"{"header":{"event_id":"two"},"event":{}}"#);
                socket.send(rejected.binary_message()).await.unwrap();
                let ack = receive_frame(&mut socket).await;
                assert_eq!(ack.header("message_id"), Some("def"));
                assert_eq!(
                    serde_json::from_slice::<Value>(&ack.payload).unwrap()["code"],
                    500
                );
                socket.close(None).await.unwrap();
            };
            let client = async {
                let mut seen = Vec::new();
                run(
                    connect(&url).await.unwrap(),
                    23,
                    DEFAULT_PING_INTERVAL,
                    |event: Value| {
                        let accepted = event["header"]["event_id"] == "one";
                        seen.push(event);
                        std::future::ready(accepted)
                    },
                )
                .await
                .unwrap();
                assert_eq!(
                    seen,
                    [
                        json!({"header": {"event_id": "one"}, "event": {"text": "hello"}}),
                        json!({"header": {"event_id": "two"}, "event": {}}),
                    ]
                );
            };
            tokio::join!(server, client);
        })
        .await
        .unwrap();
    }
}
