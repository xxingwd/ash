//! Native QQ official bot gateway ingress and passive outbound delivery.
//!
//! Ingress uses the official WebSocket gateway rather than a signed Webhook:
//! the access token comes from the official token endpoint, `/gateway` returns
//! the single platform WebSocket URL, and the connection identifies with
//! `GROUP_AND_C2C_EVENT`. The gateway sequence is advanced only after an
//! inbound request is durable in the App, so a live reconnect can resume from
//! the last handled event. The platform does not promise durable event
//! history, so the sequence intentionally stays in memory and a process
//! restart starts a fresh session instead of pretending it can replay.
//!
//! Outbound delivery claims one durable attempt per explicit retry. The inbound
//! message id and stored per-request reply sequence preserve the passive reply
//! identity; ambiguous outcomes stay Unknown, and manually retrying them can
//! still duplicate delivery outside the platform's deduplication guarantees.
use ash_app::{
    App, ChannelConfiguration, ChannelDelivery, ChannelInput, ChannelTransport, DeliveryOutcome,
};
use ash_core::{AppError, AshError, Input};
use chrono::{DateTime, Utc};
use futures::{stream::SplitSink, stream::SplitStream, SinkExt, StreamExt};
use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{net::TcpStream, sync::watch};
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;

/// Current official token endpoint used by the official SDKs.
const TOKEN_URL: &str = "https://api.bot.qq.com/app/getAppAccessToken";
/// Current official OpenAPI base; the gateway endpoint is `/gateway`.
const API_BASE: &str = "https://api.bot.qq.com";
/// `GROUP_AND_C2C_EVENT`: `GROUP_AT_MESSAGE_CREATE` and `C2C_MESSAGE_CREATE`.
const INTENTS: u64 = 1 << 25;
const TOKEN_REFRESH_MARGIN: Duration = Duration::from_secs(60);
const TOKEN_DEFAULT_TTL: Duration = Duration::from_secs(7200);
const IDENTIFY_TIMEOUT: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HELLO_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const HEARTBEAT_FLOOR: Duration = Duration::from_secs(1);
const HEARTBEAT_CEIL: Duration = Duration::from_secs(120);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const GROUP_PASSIVE_WINDOW: Duration = Duration::from_secs(5 * 60);
const C2C_PASSIVE_WINDOW: Duration = Duration::from_secs(60 * 60);

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Writer = SplitSink<Socket, Message>;
type Reader = SplitStream<Socket>;

/// QQ API failures that the worker needs to distinguish while reconnecting.
#[derive(Debug)]
enum QqError {
    /// The access token was rejected by a token-protected endpoint.
    Auth,
    Token(String),
    Gateway(String),
    Protocol(String),
}

impl std::fmt::Display for QqError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auth => formatter.write_str("QQ 访问令牌被拒绝"),
            Self::Token(message) => write!(formatter, "QQ 访问令牌失败：{message}"),
            Self::Gateway(message) => write!(formatter, "QQ 网关失败：{message}"),
            Self::Protocol(message) => write!(formatter, "QQ 协议错误：{message}"),
        }
    }
}

#[derive(Clone)]
struct Qq {
    token_url: Url,
    api: Url,
    client: Client,
    /// Production only accepts a WSS gateway on an official `*.qq.com` host.
    /// Tests accept only a WS gateway on loopback through a private constructor.
    official: bool,
}

impl Qq {
    fn production(client: Client) -> Result<Self, QqError> {
        Ok(Self {
            token_url: Url::parse(TOKEN_URL)
                .map_err(|error| QqError::Protocol(format!("内置令牌地址无效：{error}")))?,
            api: Url::parse(API_BASE)
                .map_err(|error| QqError::Protocol(format!("内置 API 地址无效：{error}")))?,
            client,
            official: true,
        })
    }

    #[cfg(test)]
    fn at(client: Client, token_url: Url, api: Url) -> Self {
        assert!(is_loopback(&token_url) && is_loopback(&api));
        Self {
            token_url,
            api,
            client,
            official: false,
        }
    }

    async fn token(&self, app_id: &str, app_secret: &str) -> Result<Token, QqError> {
        let response = self
            .client
            .post(self.token_url.clone())
            .timeout(REQUEST_TIMEOUT)
            .json(&json!({ "appId": app_id, "clientSecret": app_secret }))
            .send()
            .await
            .map_err(|error| QqError::Token(format!("无法连接令牌服务：{error}")))?;
        let status = response.status();
        if !status.is_success() {
            return Err(QqError::Token(format!("令牌服务返回 HTTP {status}")));
        }
        let payload: TokenResponse = crate::channels::response_json(response)
            .await
            .map_err(QqError::Token)?;
        if payload.access_token.is_empty() {
            return Err(QqError::Token("令牌响应缺少 access_token".into()));
        }
        let ttl = payload
            .expires_in
            .as_ref()
            .and_then(seconds)
            .map(Duration::from_secs)
            .unwrap_or(TOKEN_DEFAULT_TTL);
        let refresh_at = Instant::now()
            + ttl
                .checked_sub(TOKEN_REFRESH_MARGIN)
                .unwrap_or(Duration::from_secs(1))
                .max(Duration::from_secs(1));
        Ok(Token {
            value: payload.access_token,
            refresh_at,
        })
    }

    async fn gateway(&self, token: &str) -> Result<Url, QqError> {
        let url = endpoint(&self.api, &["gateway"])?;
        let response = self
            .client
            .get(url)
            .timeout(REQUEST_TIMEOUT)
            .header("Authorization", format!("QQBot {token}"))
            .send()
            .await
            .map_err(|error| QqError::Gateway(format!("无法连接网关服务：{error}")))?;
        let status = response.status();
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            return Err(QqError::Auth);
        }
        if !status.is_success() {
            return Err(QqError::Gateway(format!("网关服务返回 HTTP {status}")));
        }
        let payload: GatewayResponse = crate::channels::response_json(response)
            .await
            .map_err(QqError::Gateway)?;
        let url = Url::parse(&payload.url)
            .map_err(|error| QqError::Gateway(format!("网关地址无效：{error}")))?;
        if self.official {
            validate_gateway(&url)?;
        } else if !is_test_gateway(&url) {
            return Err(QqError::Gateway("测试网关必须是回环地址".into()));
        }
        Ok(url)
    }

    /// Send one claimed delivery to QQ and classify the observable outcome.
    async fn deliver(
        &self,
        delivery: &ChannelDelivery,
        channel: &ChannelConfiguration,
    ) -> DeliveryOutcome {
        let ChannelTransport::Qq {
            app_id,
            app_secret_env,
        } = &channel.transport
        else {
            return failed("渠道不是 QQ 渠道");
        };
        let Ok(peer) = Peer::parse(&delivery.conversation) else {
            return failed("QQ 回复目标会话无效");
        };
        if let Some(error) = expired(delivery.reply_context.as_deref(), peer.kind(), Utc::now()) {
            return failed(error);
        }
        let limit = peer.reply_limit();
        if delivery.sequence == 0 || delivery.sequence > limit {
            return failed(format!(
                "QQ 回复序号 {} 超出该会话允许的 1..={limit}",
                delivery.sequence
            ));
        }
        let Ok(app_secret) = std::env::var(app_secret_env) else {
            return failed("QQ 应用密钥环境变量未设置");
        };
        let token = match self.token(app_id, &app_secret).await {
            Ok(token) => token.value,
            // No send was attempted, so a token failure is a definite failure,
            // not an ambiguous delivery.
            Err(error) => return failed(error.to_string()),
        };
        let url = match message_url(&self.api, peer) {
            Ok(url) => url,
            Err(error) => return failed(error.to_string()),
        };
        let response = self
            .client
            .post(url)
            .timeout(REQUEST_TIMEOUT)
            .header("Authorization", format!("QQBot {token}"))
            .json(&json!({
                "content": delivery.text,
                "msg_type": 0,
                "msg_id": delivery.external_id,
                "msg_seq": delivery.sequence,
            }))
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) if error.is_timeout() => return unknown("QQ 回复超时，发送结果未知"),
            Err(_) => return unknown("无法连接 QQ 回复服务，发送结果未知"),
        };
        let status = response.status();
        let payload = crate::channels::response_json::<SendResponse>(response)
            .await
            .ok();
        if !status.is_success() {
            return classify_send(status, payload.as_ref());
        }
        match payload {
            Some(payload) if payload.code.is_some_and(|code| code != 0) => failed(api_error(
                "QQ 拒绝回复",
                payload.code,
                payload
                    .message
                    .as_deref()
                    .or(payload.msg.as_deref())
                    .unwrap_or(""),
            )),
            Some(SendResponse { id: Some(id), .. }) if !id.is_empty() => DeliveryOutcome::sent(id),
            Some(_) => unknown("QQ 未返回消息标识，发送结果未知"),
            None => unknown("QQ 回复响应无法识别，发送结果未知"),
        }
    }
}

struct Token {
    value: String,
    refresh_at: Instant,
}

impl Token {
    fn expired(&self) -> bool {
        Instant::now() >= self.refresh_at
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    expires_in: Option<Value>,
}

#[derive(Deserialize)]
struct GatewayResponse {
    #[serde(default)]
    url: String,
}

#[derive(Deserialize)]
struct SendResponse {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    code: Option<i64>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    msg: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct ReplyContext {
    #[serde(default)]
    created_at: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Group,
    C2c,
}

impl Kind {
    fn passive_window(self) -> Duration {
        match self {
            Self::Group => GROUP_PASSIVE_WINDOW,
            Self::C2c => C2C_PASSIVE_WINDOW,
        }
    }
}

#[derive(Clone, Copy)]
enum Peer<'a> {
    Group(&'a str),
    C2c(&'a str),
}

impl<'a> Peer<'a> {
    /// Routing is exact: `group:<group_openid>` or `c2c:<user_openid>`.
    fn parse(conversation: &'a str) -> Result<Self, ()> {
        if let Some(id) = conversation.strip_prefix("group:") {
            return (!id.is_empty()).then_some(Self::Group(id)).ok_or(());
        }
        if let Some(id) = conversation.strip_prefix("c2c:") {
            return (!id.is_empty()).then_some(Self::C2c(id)).ok_or(());
        }
        Err(())
    }

    fn kind(self) -> Kind {
        match self {
            Self::Group(_) => Kind::Group,
            Self::C2c(_) => Kind::C2c,
        }
    }

    /// The platform allows at most five passive replies per group message and
    /// four per C2C message. `msg_seq` is the index within that quota.
    fn reply_limit(self) -> u32 {
        match self {
            Self::Group(_) => 5,
            Self::C2c(_) => 4,
        }
    }
}

fn endpoint(base: &Url, segments: &[&str]) -> Result<Url, QqError> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|_| QqError::Protocol("QQ API 地址不能作为基础地址".into()))?
        .extend(segments.iter().copied());
    Ok(url)
}

fn message_url(base: &Url, peer: Peer<'_>) -> Result<Url, QqError> {
    let mut url = endpoint(base, &["v2"])?;
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| QqError::Protocol("QQ API 地址不能作为基础地址".into()))?;
        match peer {
            Peer::Group(id) => {
                segments.push("groups");
                segments.push(id);
            }
            Peer::C2c(id) => {
                segments.push("users");
                segments.push(id);
            }
        }
        segments.push("messages");
    }
    Ok(url)
}

/// The platform returns the gateway URL; production trusts only WSS on an
/// official `*.qq.com` host, so a compromised or misconfigured response cannot
/// redirect the bot to an arbitrary WebSocket endpoint.
fn validate_gateway(url: &Url) -> Result<(), QqError> {
    if url.scheme() != "wss" {
        return Err(QqError::Gateway("网关地址必须是 wss".into()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(QqError::Gateway("网关地址不能包含用户信息".into()));
    }
    if url.port().is_some_and(|port| port != 443) {
        return Err(QqError::Gateway("网关地址必须使用 443 端口".into()));
    }
    let host = url
        .host_str()
        .ok_or_else(|| QqError::Gateway("网关地址缺少主机".into()))?;
    if host != "qq.com" && !host.ends_with(".qq.com") {
        return Err(QqError::Gateway(format!(
            "网关地址主机 {host} 不是官方 QQ 域名"
        )));
    }
    Ok(())
}

#[cfg(test)]
fn is_loopback(url: &Url) -> bool {
    matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "::1"))
}

fn is_test_gateway(url: &Url) -> bool {
    #[cfg(test)]
    {
        url.scheme() == "ws" && is_loopback(url)
    }
    #[cfg(not(test))]
    {
        let _ = url;
        false
    }
}

fn seconds(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
}

fn api_error(prefix: &str, code: Option<i64>, message: &str) -> String {
    match (code, message.trim().is_empty()) {
        (Some(code), false) => format!("{prefix}（{code}: {message}）"),
        (Some(code), true) => format!("{prefix}（{code}）"),
        (None, false) => format!("{prefix}（{message}）"),
        (None, true) => prefix.to_owned(),
    }
}

fn failed(error: impl Into<String>) -> DeliveryOutcome {
    DeliveryOutcome::failed(error)
}

fn unknown(error: impl Into<String>) -> DeliveryOutcome {
    DeliveryOutcome::unknown(error)
}

fn classify_send(status: StatusCode, payload: Option<&SendResponse>) -> DeliveryOutcome {
    let detail = payload.map(|payload| {
        api_error(
            "QQ 拒绝回复",
            payload.code,
            payload
                .message
                .as_deref()
                .or(payload.msg.as_deref())
                .unwrap_or(""),
        )
    });
    // A known rejection is not retried automatically. 5xx and timeouts may have
    // been accepted before the connection failed, so they stay Unknown.
    if status.as_u16() == 408 {
        return unknown("QQ 回复超时，发送结果未知");
    }
    if status.is_client_error() {
        return failed(detail.unwrap_or_else(|| format!("QQ 拒绝回复（HTTP {status}）")));
    }
    unknown(detail.unwrap_or_else(|| format!("QQ 回复服务异常（HTTP {status}），发送结果未知")))
}

fn expired(context: Option<&str>, kind: Kind, now: DateTime<Utc>) -> Option<String> {
    let context = context?;
    let created_at = serde_json::from_str::<ReplyContext>(context)
        .ok()?
        .created_at?;
    let created_at = DateTime::parse_from_rfc3339(&created_at)
        .ok()?
        .with_timezone(&Utc);
    let age = now.signed_duration_since(created_at);
    let limit = kind.passive_window();
    (age.num_seconds() > limit.as_secs() as i64).then(|| {
        format!(
            "QQ 被动回复窗口已过期（{} 秒 > {} 秒）",
            age.num_seconds(),
            limit.as_secs()
        )
    })
}

/// Start one official QQ gateway worker for all enabled routes of an account.
///
/// Storage enforces identical credentials for this account's bindings. Route
/// updates preserve the live connection and its last durable session sequence;
/// only a transport change or removing every route makes the host stop it.
pub(crate) async fn receive(
    app: Arc<App>,
    routes: watch::Receiver<Vec<ChannelConfiguration>>,
    stop: CancellationToken,
) {
    let qq = crate::channels::production_client()
        .map_err(|_| QqError::Protocol("无法创建 HTTP 客户端".into()))
        .and_then(Qq::production);
    let qq = match qq {
        Ok(qq) => qq,
        Err(error) => {
            tracing::error!(%error, "QQ 网关无法启动，等待配置重建");
            stop.cancelled().await;
            return;
        }
    };
    run_worker(app, routes, stop, qq).await;
}

/// Send one claimed delivery to QQ. 5xx and ambiguous network failures remain
/// Unknown; a definite API rejection remains Failed and is never retried
/// automatically.
pub(crate) async fn deliver(
    client: &Client,
    delivery: &ChannelDelivery,
    channel: &ChannelConfiguration,
) -> DeliveryOutcome {
    let qq = match Qq::production(client.clone()) {
        Ok(qq) => qq,
        Err(error) => return failed(error.to_string()),
    };
    qq.deliver(delivery, channel).await
}

async fn run_worker(
    app: Arc<App>,
    routes: watch::Receiver<Vec<ChannelConfiguration>>,
    stop: CancellationToken,
    qq: Qq,
) {
    let Some(channel) = routes.borrow().first().cloned() else {
        return;
    };
    let ChannelTransport::Qq {
        app_id,
        app_secret_env,
    } = &channel.transport
    else {
        return;
    };
    let app_id = app_id.clone();
    let app_secret_env = app_secret_env.clone();
    let mut token: Option<Token> = None;
    let mut session: Option<Session> = None;
    let mut backoff = Backoff::new();
    loop {
        if stop.is_cancelled() {
            return;
        }
        let app_secret = match std::env::var(&app_secret_env) {
            Ok(secret) if !secret.is_empty() => secret,
            _ => {
                tracing::warn!(channel = %channel.id, variable = %app_secret_env, "QQ 应用密钥环境变量未设置");
                if !backoff.wait(&stop).await {
                    return;
                }
                continue;
            }
        };
        if token.as_ref().is_none_or(Token::expired) {
            let token_result = tokio::select! {
                _ = stop.cancelled() => return,
                result = qq.token(&app_id, &app_secret) => result,
            };
            match token_result {
                Ok(value) => token = Some(value),
                Err(error) => {
                    tracing::warn!(channel = %channel.id, %error, "无法获取 QQ 访问令牌");
                    if !backoff.wait(&stop).await {
                        return;
                    }
                    continue;
                }
            }
        }
        let Some(access_token) = token.as_ref().map(|token| token.value.clone()) else {
            continue;
        };
        let gateway_result = tokio::select! {
            _ = stop.cancelled() => return,
            result = qq.gateway(&access_token) => result,
        };
        let gateway = match gateway_result {
            Ok(url) => url,
            Err(QqError::Auth) => {
                tracing::warn!(channel = %channel.id, "QQ 网关拒绝访问令牌，重新获取");
                token = None;
                if !backoff.wait(&stop).await {
                    return;
                }
                continue;
            }
            Err(error) => {
                tracing::warn!(channel = %channel.id, %error, "无法获取 QQ 网关地址");
                if !backoff.wait(&stop).await {
                    return;
                }
                continue;
            }
        };
        match connect(
            &app,
            &routes,
            &gateway,
            &access_token,
            &mut session,
            &mut backoff,
            &stop,
        )
        .await
        {
            End::Stopped => return,
            End::Reconnect => {}
            End::InvalidSession => session = None,
            End::Auth => {
                token = None;
                session = None;
            }
        }
        if !backoff.wait(&stop).await {
            return;
        }
    }
}

#[derive(Debug)]
enum End {
    Stopped,
    Reconnect,
    InvalidSession,
    Auth,
}

struct Session {
    id: String,
    seq: Option<u64>,
}

struct Backoff {
    next: Duration,
}

impl Backoff {
    fn new() -> Self {
        Self {
            next: Duration::from_secs(1),
        }
    }

    fn reset(&mut self) {
        self.next = Duration::from_secs(1);
    }

    async fn wait(&mut self, stop: &CancellationToken) -> bool {
        let delay = self.next;
        self.next = (self.next * 2).min(MAX_BACKOFF);
        tokio::select! {
            _ = stop.cancelled() => false,
            _ = tokio::time::sleep(delay) => true,
        }
    }
}

async fn connect(
    app: &App,
    routes: &watch::Receiver<Vec<ChannelConfiguration>>,
    gateway: &Url,
    token: &str,
    session: &mut Option<Session>,
    backoff: &mut Backoff,
    stop: &CancellationToken,
) -> End {
    let socket = tokio::select! {
        _ = stop.cancelled() => return End::Stopped,
        result = tokio::time::timeout(CONNECT_TIMEOUT, connect_async(gateway.as_str())) => match result {
            Ok(Ok((socket, _))) => socket,
            Ok(Err(error)) => {
                tracing::warn!(%error, "无法连接 QQ 网关");
                return End::Reconnect;
            }
            Err(_) => {
                tracing::warn!("QQ 网关连接超时");
                return End::Reconnect;
            }
        },
    };
    let Some(channel) = routes.borrow().first().cloned() else {
        return End::Stopped;
    };
    let (mut sink, mut stream) = socket.split();
    let mut context = StreamContext {
        app,
        channel: &channel.id,
        routes,
        token,
        session,
        backoff,
        stop,
    };
    let end = stream_loop(&mut sink, &mut stream, &mut context).await;
    let _ = tokio::time::timeout(Duration::from_secs(1), sink.close()).await;
    end
}

struct StreamContext<'a> {
    app: &'a App,
    channel: &'a str,
    routes: &'a watch::Receiver<Vec<ChannelConfiguration>>,
    token: &'a str,
    session: &'a mut Option<Session>,
    backoff: &'a mut Backoff,
    stop: &'a CancellationToken,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Identifying,
    Resuming,
    Ready,
}

async fn stream_loop(
    sink: &mut Writer,
    stream: &mut Reader,
    context: &mut StreamContext<'_>,
) -> End {
    let hello = tokio::select! {
        _ = context.stop.cancelled() => return End::Stopped,
        _ = tokio::time::sleep(HELLO_TIMEOUT) => {
            tracing::warn!(channel = context.channel, "QQ 网关 Hello 超时");
            return End::Reconnect;
        }
        message = stream.next() => match message {
            Some(Ok(Message::Text(text))) => match serde_json::from_str::<Payload>(text.as_str()) {
                Ok(payload) => payload,
                Err(error) => {
                    tracing::warn!(channel = context.channel, %error, "QQ 网关首帧无法解析");
                    return End::Reconnect;
                }
            },
            Some(Ok(Message::Close(_))) | None => return End::Reconnect,
            Some(Err(error)) => {
                tracing::warn!(channel = context.channel, %error, "QQ 网关首帧读取失败");
                return End::Reconnect;
            }
            _ => return End::Reconnect,
        },
    };
    if hello.op != 10 {
        tracing::warn!(
            channel = context.channel,
            op = hello.op,
            "QQ 网关首帧不是 Hello"
        );
        return End::Reconnect;
    }
    let Some(interval) = heartbeat_interval(&hello.d) else {
        tracing::warn!(channel = context.channel, "QQ Hello 缺少有效心跳周期");
        return End::Reconnect;
    };
    let mut phase = if context.session.is_some() {
        Phase::Resuming
    } else {
        Phase::Identifying
    };
    let deadline = tokio::time::Instant::now() + IDENTIFY_TIMEOUT;
    let identify = match context.session.as_ref() {
        Some(session) => json!({
            "op": 6,
            "d": {
                "token": format!("QQBot {}", context.token),
                "session_id": session.id,
                "seq": session.seq,
            }
        }),
        None => json!({
            "op": 2,
            "d": {
                "token": format!("QQBot {}", context.token),
                "intents": INTENTS,
                "shard": [0, 1],
                "properties": {
                    "$os": std::env::consts::OS,
                    "$browser": "ash",
                    "$device": "ash",
                }
            }
        }),
    };
    if send_json(sink, identify, context.stop).await.is_err() {
        return End::Reconnect;
    }
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut awaiting_ack = false;
    let end = loop {
        tokio::select! {
            _ = context.stop.cancelled() => break End::Stopped,
            _ = tokio::time::sleep_until(deadline), if phase != Phase::Ready => {
                tracing::warn!(channel = context.channel, "QQ 网关鉴权超时");
                break End::Reconnect;
            }
            _ = tick.tick() => {
                if phase == Phase::Identifying {
                    continue;
                }
                if awaiting_ack {
                    tracing::warn!(channel = context.channel, "QQ 网关心跳未收到 ACK");
                    break End::Reconnect;
                }
                let seq = context.session
                    .as_ref()
                    .and_then(|session| session.seq)
                    .map(Value::from)
                    .unwrap_or(Value::Null);
                if send_json(sink, json!({ "op": 1, "d": seq }), context.stop).await.is_err() {
                    break End::Reconnect;
                }
                awaiting_ack = true;
            }
            message = stream.next() => {
                let message = match message {
                    Some(Ok(message)) => message,
                    Some(Err(error)) => {
                        tracing::warn!(channel = context.channel, %error, "QQ 网关读取失败");
                        break End::Reconnect;
                    }
                    None => break End::Reconnect,
                };
                match message {
                    Message::Text(text) => {
                        let payload: Payload = match serde_json::from_str(text.as_str()) {
                            Ok(payload) => payload,
                            Err(error) => {
                                tracing::warn!(channel = context.channel, %error, "QQ 网关消息无法解析");
                                continue;
                            }
                        };
                        match payload.op {
                            0 => {
                                let Some(event) = payload.t.as_deref() else {
                                    continue;
                                };
                                match event {
                                    "READY" => {
                                        if phase != Phase::Identifying {
                                            break End::InvalidSession;
                                        }
                                        let Some(id) = payload
                                            .d
                                            .get("session_id")
                                            .and_then(Value::as_str)
                                            .filter(|id| !id.is_empty())
                                        else {
                                            tracing::warn!(channel = context.channel, "QQ READY 缺少 session_id");
                                            break End::Reconnect;
                                        };
                                        *context.session = Some(Session { id: id.to_owned(), seq: payload.s });
                                        phase = Phase::Ready;
                                        awaiting_ack = false;
                                        context.backoff.reset();
                                        tracing::info!(channel = context.channel, "QQ 机器人网关已就绪");
                                    }
                                    "RESUMED" => {
                                        if phase != Phase::Resuming {
                                            break End::InvalidSession;
                                        }
                                        let Some(current) = context.session.as_mut() else {
                                            tracing::warn!(channel = context.channel, "QQ RESUMED 没有可恢复的会话");
                                            break End::Reconnect;
                                        };
                                        if let Some(seq) = payload.s {
                                            current.seq = Some(current.seq.map_or(seq, |handled| handled.max(seq)));
                                        }
                                        phase = Phase::Ready;
                                        awaiting_ack = false;
                                        context.backoff.reset();
                                        tracing::info!(channel = context.channel, "QQ 机器人网关已恢复");
                                    }
                                    "GROUP_AT_MESSAGE_CREATE" | "C2C_MESSAGE_CREATE" => {
                                        if phase == Phase::Identifying {
                                            tracing::debug!(channel = context.channel, event, "QQ 事件早于 READY，跳过");
                                            continue;
                                        }
                                        let Some(input) = message_input(event, &payload.d) else {
                                            tracing::debug!(channel = context.channel, event, "QQ 消息不含可接收的文本");
                                            advance(context.session, payload.s);
                                            continue;
                                        };
                                        let channel = context.routes.borrow().iter().find(|channel| {
                                            channel.conversation == input.conversation
                                        }).cloned();
                                        let Some(channel) = channel else {
                                            tracing::debug!(conversation = %input.conversation, "QQ 会话没有绑定，跳过");
                                            advance(context.session, payload.s);
                                            continue;
                                        };
                                        match context.app.receive_channel(channel.id.clone(), input).await {
                                            Ok(_) => {}
                                            Err(error) if rejected(&error) => {
                                                tracing::warn!(channel = %channel.id, %error, "QQ 入站消息被拒绝，跳过");
                                            }
                                            Err(error) => {
                                                tracing::warn!(channel = %channel.id, %error, "QQ 入站消息暂未持久化，保留序号并重连");
                                                break End::Reconnect;
                                            }
                                        }
                                        advance(context.session, payload.s);
                                    }
                                    _ => advance(context.session, payload.s),
                                }
                            }
                            1 => {
                                // The gateway can request an immediate heartbeat.
                                let seq = context.session
                                    .as_ref()
                                    .and_then(|session| session.seq)
                                    .map(Value::from)
                                    .unwrap_or(Value::Null);
                                if send_json(sink, json!({ "op": 1, "d": seq }), context.stop).await.is_err() {
                                    break End::Reconnect;
                                }
                            }
                            7 => {
                                tracing::info!(channel = context.channel, "QQ 网关要求重连");
                                break End::Reconnect;
                            }
                            9 => {
                                tracing::warn!(channel = context.channel, "QQ 网关会话无效，重新鉴权");
                                break End::InvalidSession;
                            }
                            10 => {}
                            11 => awaiting_ack = false,
                            op => tracing::debug!(channel = context.channel, op, "忽略 QQ 网关 opcode"),
                        }
                    }
                    Message::Close(frame) => {
                        let code = frame.map(|frame| u16::from(frame.code));
                        break match code {
                            Some(4004) => End::Auth,
                            Some(9001 | 9005) => End::InvalidSession,
                            _ => End::Reconnect,
                        };
                    }
                    Message::Ping(_) | Message::Pong(_) | Message::Binary(_) | Message::Frame(_) => {}
                }
            }
        }
    };
    tracing::debug!(channel = context.channel, "QQ 网关连接结束");
    end
}

#[derive(Deserialize)]
struct Payload {
    op: u8,
    #[serde(default)]
    s: Option<u64>,
    #[serde(default)]
    t: Option<String>,
    #[serde(default)]
    d: Value,
}

fn heartbeat_interval(data: &Value) -> Option<Duration> {
    let millis = data.get("heartbeat_interval")?.as_u64()?;
    (millis > 0).then(|| Duration::from_millis(millis).clamp(HEARTBEAT_FLOOR, HEARTBEAT_CEIL))
}

async fn send_json(sink: &mut Writer, payload: Value, stop: &CancellationToken) -> Result<(), ()> {
    tokio::select! {
        _ = stop.cancelled() => Err(()),
        result = tokio::time::timeout(
            WRITE_TIMEOUT,
            sink.send(Message::Text(payload.to_string().into())),
        ) => result.map_err(|_| ())?.map_err(|_| ()),
    }
}

fn advance(session: &mut Option<Session>, seq: Option<u64>) {
    let (Some(session), Some(seq)) = (session, seq) else {
        return;
    };
    if session.seq.is_none_or(|handled| seq > handled) {
        session.seq = Some(seq);
    }
}

/// Only explicit business rejections consume the event. Storage, IO and any
/// other infrastructure failure keep the last durable sequence for replay.
fn rejected(error: &AshError) -> bool {
    matches!(
        error,
        AshError::App(
            AppError::Busy
                | AppError::Conflict
                | AppError::NotFound
                | AppError::Forbidden
                | AppError::PayloadTooLarge
        )
    )
}

/// Translate one official group/C2C create event into a trusted input.
///
/// Routing and sender identity come only from the platform payload: group
/// messages use `member_openid`, C2C messages use `user_openid`. The configured
/// conversation and exact sender allowlist are enforced when the App persists
/// the request, not here.
fn message_input(event: &str, data: &Value) -> Option<ChannelInput> {
    if data.pointer("/author/bot").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    if !is_text_message(data) {
        return None;
    }
    let content = data.get("content")?.as_str()?.trim();
    if content.is_empty() {
        return None;
    }
    let external_id = data
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())?
        .to_owned();
    let timestamp = data
        .get("timestamp")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let (conversation, sender) = match event {
        "GROUP_AT_MESSAGE_CREATE" => {
            let group = data
                .get("group_openid")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())?;
            let sender = data
                .pointer("/author/member_openid")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())?;
            (format!("group:{group}"), sender.to_owned())
        }
        "C2C_MESSAGE_CREATE" => {
            let sender = data
                .pointer("/author/user_openid")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())?;
            (format!("c2c:{sender}"), sender.to_owned())
        }
        _ => return None,
    };
    let reply_context = Some(
        serde_json::to_string(&ReplyContext {
            created_at: Some(timestamp.to_owned()),
        })
        .ok()?,
    );
    Some(ChannelInput {
        external_id,
        conversation,
        sender,
        reply_context,
        input: Input::user(content),
    })
}

/// Current official examples carry `message_type: 0` for text. Older gateway
/// payloads may omit it; only treat that as text when no attachment, ARK or
/// referenced-message element could hide non-text content behind `content`.
fn is_text_message(data: &Value) -> bool {
    match data.get("message_type") {
        Some(value) => seconds(value) == Some(0),
        None => {
            let no_attachments = data
                .get("attachments")
                .and_then(Value::as_array)
                .is_none_or(|attachments| attachments.is_empty());
            let no_ark = data.get("ark_data").is_none_or(Value::is_null);
            let no_elements = data
                .get("msg_elements")
                .and_then(Value::as_array)
                .is_none_or(|elements| elements.is_empty());
            no_attachments && no_ark && no_elements
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_agent::Profile;
    use ash_app::{BotConfiguration, CreateBot, DeliveryState};
    use ash_core::{
        ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, SessionId, StopReason,
    };
    use axum::{
        extract::{
            ws::{Message as WsMessage, WebSocket, WebSocketUpgrade},
            Path, State,
        },
        http::HeaderMap,
        response::{IntoResponse, Response},
        routing::{get, post},
        Json, Router,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };
    use tokio::{net::TcpListener, sync::Semaphore, task::JoinHandle};

    fn group_event(id: &str) -> Value {
        json!({
            "id": id,
            "author": {
                "id": "member-1",
                "member_openid": "member-1",
                "member_role": "member",
                "username": "小明",
                "bot": false
            },
            "content": " /今日天气 ",
            "group_openid": "g1",
            "message_type": 0,
            "timestamp": "2026-07-21T10:00:00+08:00"
        })
    }

    fn c2c_event(id: &str) -> Value {
        json!({
            "id": id,
            "author": {
                "id": "user-1",
                "user_openid": "user-1",
                "username": "Alice",
                "bot": false
            },
            "content": "你好",
            "message_type": 0,
            "timestamp": "2026-07-21T10:00:00+08:00"
        })
    }

    fn reply_context(input: &ChannelInput) -> Value {
        serde_json::from_str(input.reply_context.as_deref().unwrap()).unwrap()
    }

    #[test]
    fn group_events_use_member_openid_and_group_conversation() {
        let input = message_input("GROUP_AT_MESSAGE_CREATE", &group_event("m1")).unwrap();
        assert_eq!(input.external_id, "m1");
        assert_eq!(input.conversation, "group:g1");
        assert_eq!(input.sender, "member-1");
        assert_eq!(input.input.text(), "/今日天气");
        let context = reply_context(&input);
        assert_eq!(
            context,
            json!({ "created_at": "2026-07-21T10:00:00+08:00" })
        );
    }

    #[test]
    fn c2c_events_use_user_openid_for_route_and_sender() {
        let input = message_input("C2C_MESSAGE_CREATE", &c2c_event("m2")).unwrap();
        assert_eq!(input.external_id, "m2");
        assert_eq!(input.conversation, "c2c:user-1");
        assert_eq!(input.sender, "user-1");
        assert_eq!(input.input.text(), "你好");
        assert_eq!(
            reply_context(&input),
            json!({ "created_at": "2026-07-21T10:00:00+08:00" })
        );
    }

    #[test]
    fn reply_context_is_derived_from_the_event_so_duplicates_fingerprint_identically() {
        let event = group_event("m1");
        let first = message_input("GROUP_AT_MESSAGE_CREATE", &event).unwrap();
        let second = message_input("GROUP_AT_MESSAGE_CREATE", &event).unwrap();
        assert_eq!(first.reply_context, second.reply_context);
    }

    #[test]
    fn only_user_text_events_with_identity_become_input() {
        let mut bot = group_event("m1");
        bot["author"]["bot"] = json!(true);
        assert!(message_input("GROUP_AT_MESSAGE_CREATE", &bot).is_none());

        let mut media = group_event("m1");
        media["message_type"] = json!(3);
        assert!(message_input("GROUP_AT_MESSAGE_CREATE", &media).is_none());

        let mut string_type = group_event("m1");
        string_type["message_type"] = json!("0");
        assert!(message_input("GROUP_AT_MESSAGE_CREATE", &string_type).is_some());

        let mut legacy_text = group_event("m1");
        legacy_text.as_object_mut().unwrap().remove("message_type");
        assert!(message_input("GROUP_AT_MESSAGE_CREATE", &legacy_text).is_some());

        let mut legacy_attachment = group_event("m1");
        legacy_attachment
            .as_object_mut()
            .unwrap()
            .remove("message_type");
        legacy_attachment["attachments"] = json!([{ "content_type": "image/png" }]);
        assert!(message_input("GROUP_AT_MESSAGE_CREATE", &legacy_attachment).is_none());

        let mut empty = group_event("m1");
        empty["content"] = json!("   ");
        assert!(message_input("GROUP_AT_MESSAGE_CREATE", &empty).is_none());

        let mut missing_group = group_event("m1");
        missing_group
            .as_object_mut()
            .unwrap()
            .remove("group_openid");
        assert!(message_input("GROUP_AT_MESSAGE_CREATE", &missing_group).is_none());

        assert!(message_input("AT_MESSAGE_CREATE", &group_event("m1")).is_none());
        assert!(message_input("C2C_MESSAGE_CREATE", &group_event("m1")).is_none());
    }

    #[test]
    fn only_known_business_rejections_can_consume_an_unpersisted_event() {
        for error in [
            AppError::Busy,
            AppError::Conflict,
            AppError::NotFound,
            AppError::Forbidden,
            AppError::PayloadTooLarge,
        ] {
            assert!(rejected(&error.into()));
        }
        for error in [
            AppError::Overloaded,
            AppError::StorageUnavailable,
            AppError::OutcomeUnknown,
        ] {
            assert!(!rejected(&error.into()));
        }
        assert!(!rejected(&AshError::Storage("database unavailable".into())));
        assert!(!rejected(&AshError::Io(std::io::Error::other("disk full"))));
        assert!(!rejected(&AshError::Cancelled));
    }

    #[test]
    fn sequence_advances_monotonically() {
        let mut session = Some(Session {
            id: "session".into(),
            seq: Some(10),
        });
        advance(&mut session, None);
        advance(&mut session, Some(9));
        assert_eq!(session.as_ref().unwrap().seq, Some(10));
        advance(&mut session, Some(11));
        assert_eq!(session.as_ref().unwrap().seq, Some(11));
    }

    #[test]
    fn routing_accepts_only_exact_group_and_c2c_conversations() {
        assert!(matches!(Peer::parse("group:g1"), Ok(Peer::Group("g1"))));
        assert!(matches!(Peer::parse("c2c:u1"), Ok(Peer::C2c("u1"))));
        assert!(Peer::parse("g1").is_err());
        assert!(Peer::parse("group:").is_err());
        assert!(Peer::parse("c2c:").is_err());
        assert!(Peer::parse("group:g1/extra").is_ok());
    }

    #[test]
    fn passive_windows_match_the_official_group_and_c2c_limits() {
        let now = DateTime::parse_from_rfc3339("2026-07-21T10:06:00+00:00")
            .unwrap()
            .with_timezone(&Utc);
        let context =
            |timestamp: &str| Some(json!({ "created_at": timestamp, "kind": "group" }).to_string());
        assert!(expired(
            context("2026-07-21T10:00:00+00:00").as_deref(),
            Kind::Group,
            now
        )
        .is_some());
        assert!(expired(
            context("2026-07-21T10:02:00+00:00").as_deref(),
            Kind::Group,
            now
        )
        .is_none());
        assert!(expired(
            context("2026-07-21T09:06:00+00:00").as_deref(),
            Kind::C2c,
            now
        )
        .is_none());
        assert!(expired(
            context("2026-07-21T09:00:00+00:00").as_deref(),
            Kind::C2c,
            now
        )
        .is_some());
        assert!(expired(Some("not-json"), Kind::Group, now).is_none());
        assert!(expired(None, Kind::Group, now).is_none());
    }

    #[test]
    fn gateway_urls_must_be_wss_on_an_official_qq_host() {
        for accepted in [
            "wss://api.sgroup.qq.com/websocket",
            "wss://api.bot.qq.com/websocket/",
            "wss://qq.com/websocket",
        ] {
            validate_gateway(&Url::parse(accepted).unwrap()).unwrap();
        }
        for rejected in [
            "ws://api.sgroup.qq.com/websocket",
            "https://api.sgroup.qq.com/websocket",
            "wss://evil.example/websocket",
            "wss://qq.com.evil/websocket",
            "wss://user@api.sgroup.qq.com/websocket",
            "wss://api.sgroup.qq.com:8443/websocket",
        ] {
            assert!(
                validate_gateway(&Url::parse(rejected).unwrap()).is_err(),
                "{rejected}"
            );
        }
    }

    #[test]
    fn openids_are_percent_encoded_in_message_paths() {
        let api = Url::parse("https://api.sgroup.qq.com").unwrap();
        assert_eq!(
            message_url(&api, Peer::Group("g/1")).unwrap().as_str(),
            "https://api.sgroup.qq.com/v2/groups/g%2F1/messages"
        );
        assert_eq!(
            message_url(&api, Peer::C2c("u 1")).unwrap().as_str(),
            "https://api.sgroup.qq.com/v2/users/u%201/messages"
        );
    }

    fn delivery(conversation: &str, external_id: &str, sequence: u32) -> ChannelDelivery {
        ChannelDelivery {
            id: "delivery-1".into(),
            channel_id: "qq".into(),
            input_id: ash_core::MessageId::new(),
            external_id: external_id.into(),
            conversation: conversation.into(),
            reply_context: Some(
                json!({ "created_at": Utc::now().to_rfc3339(), "kind": "group" }).to_string(),
            ),
            sequence,
            text: "answer".into(),
            state: DeliveryState::Sending,
            attempts: 1,
            receipt: None,
            error: None,
        }
    }

    fn configuration() -> ChannelConfiguration {
        ChannelConfiguration {
            id: "qq".into(),
            name: "QQ".into(),
            bot_id: SessionId::new(),
            transport: ChannelTransport::Qq {
                app_id: "app".into(),
                app_secret_env: "ASH_TEST_QQ_SECRET".into(),
            },
            conversation: "group:g1".into(),
            allowed_senders: vec!["member-1".into()],
            enabled: true,
        }
    }

    #[derive(Clone)]
    struct Captured {
        path: String,
        authorization: String,
        body: Value,
    }

    struct FakeState {
        seen: Mutex<Vec<Captured>>,
        status: StatusCode,
        reply: Value,
    }

    async fn token(State(state): State<Arc<FakeState>>, Json(body): Json<Value>) -> Json<Value> {
        state.seen.lock().unwrap().push(Captured {
            path: "token".into(),
            authorization: String::new(),
            body,
        });
        Json(json!({ "access_token": "token", "expires_in": "7200" }))
    }

    async fn send(
        State(state): State<Arc<FakeState>>,
        Path((scope, id)): Path<(String, String)>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> impl IntoResponse {
        state.seen.lock().unwrap().push(Captured {
            path: format!("{scope}/{id}"),
            authorization: headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned(),
            body,
        });
        (state.status, Json(state.reply.clone()))
    }

    async fn fake_api(status: StatusCode, reply: Value) -> (Url, JoinHandle<()>, Arc<FakeState>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(FakeState {
            seen: Mutex::new(Vec::new()),
            status,
            reply,
        });
        let router = Router::new()
            .route("/app/getAppAccessToken", post(token))
            .route("/v2/{scope}/{id}/messages", post(send))
            .with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (
            Url::parse(&format!("http://{address}")).unwrap(),
            server,
            state,
        )
    }

    async fn closed_api() -> Url {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        Url::parse(&format!("http://{address}")).unwrap()
    }

    fn qq_at(api: &Url) -> Qq {
        Qq::at(
            Client::new(),
            api.join("app/getAppAccessToken").unwrap(),
            api.clone(),
        )
    }

    #[tokio::test]
    async fn group_reply_uses_the_inbound_message_id_and_stored_sequence() {
        std::env::set_var("ASH_TEST_QQ_SECRET", "secret");
        let (api, server, state) = fake_api(StatusCode::OK, json!({ "id": "sent-1" })).await;
        let outcome = qq_at(&api)
            .deliver(&delivery("group:g1", "m1", 2), &configuration())
            .await;
        assert_eq!(outcome.state(), DeliveryState::Sent);
        assert_eq!(outcome.receipt(), Some("sent-1"));
        let seen = state.seen.lock().unwrap();
        assert_eq!(seen[0].path, "token");
        assert_eq!(seen[0].body["appId"], "app");
        assert_eq!(seen[0].body["clientSecret"], "secret");
        assert_eq!(seen[1].path, "groups/g1");
        assert_eq!(seen[1].authorization, "QQBot token");
        assert_eq!(seen[1].body["content"], "answer");
        assert_eq!(seen[1].body["msg_type"], 0);
        assert_eq!(seen[1].body["msg_id"], "m1");
        assert_eq!(seen[1].body["msg_seq"], 2);
        server.abort();
    }

    #[tokio::test]
    async fn c2c_replies_use_the_user_message_endpoint() {
        std::env::set_var("ASH_TEST_QQ_SECRET", "secret");
        let (api, server, state) = fake_api(StatusCode::OK, json!({ "id": "sent-2" })).await;
        let outcome = qq_at(&api)
            .deliver(&delivery("c2c:user-1", "m2", 4), &configuration())
            .await;
        assert_eq!(outcome.state(), DeliveryState::Sent);
        let seen = state.seen.lock().unwrap();
        assert_eq!(seen[1].path, "users/user-1");
        assert_eq!(seen[1].body["msg_seq"], 4);
        server.abort();
    }

    #[tokio::test]
    async fn definite_rejections_and_ambiguous_failures_are_classified_without_resend() {
        std::env::set_var("ASH_TEST_QQ_SECRET", "secret");

        let (api, server, _) = fake_api(
            StatusCode::BAD_REQUEST,
            json!({ "code": 40034, "message": "bad request" }),
        )
        .await;
        let outcome = qq_at(&api)
            .deliver(&delivery("group:g1", "m1", 1), &configuration())
            .await;
        assert_eq!(outcome.state(), DeliveryState::Failed);
        assert!(outcome.error().unwrap().contains("40034"));
        server.abort();

        let (api, server, _) = fake_api(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "message": "down" }),
        )
        .await;
        let outcome = qq_at(&api)
            .deliver(&delivery("group:g1", "m1", 1), &configuration())
            .await;
        assert_eq!(outcome.state(), DeliveryState::Unknown);
        server.abort();

        let (api, server, _) = fake_api(
            StatusCode::OK,
            json!({ "code": 40054, "message": "rejected", "id": "not-a-success" }),
        )
        .await;
        let outcome = qq_at(&api)
            .deliver(&delivery("group:g1", "m1", 1), &configuration())
            .await;
        assert_eq!(outcome.state(), DeliveryState::Failed);
        assert!(outcome.error().unwrap().contains("40054"));
        server.abort();

        let (api, server, _) = fake_api(StatusCode::OK, json!({})).await;
        let outcome = qq_at(&api)
            .deliver(&delivery("group:g1", "m1", 1), &configuration())
            .await;
        assert_eq!(outcome.state(), DeliveryState::Unknown);
        server.abort();

        let (token_api, server, _) = fake_api(StatusCode::OK, json!({})).await;
        let qq = Qq::at(
            Client::new(),
            token_api.join("app/getAppAccessToken").unwrap(),
            closed_api().await,
        );
        let outcome = qq
            .deliver(&delivery("group:g1", "m1", 1), &configuration())
            .await;
        assert_eq!(outcome.state(), DeliveryState::Unknown);
        server.abort();
    }

    #[tokio::test]
    async fn expired_or_out_of_quota_replies_do_not_reach_the_platform() {
        std::env::set_var("ASH_TEST_QQ_SECRET", "secret");
        let (api, server, state) = fake_api(StatusCode::OK, json!({ "id": "sent" })).await;
        let qq = qq_at(&api);

        let mut expired = delivery("group:g1", "m1", 1);
        expired.reply_context =
            Some(json!({ "created_at": "2020-01-01T00:00:00+00:00", "kind": "group" }).to_string());
        let outcome = qq.deliver(&expired, &configuration()).await;
        assert_eq!(outcome.state(), DeliveryState::Failed);
        assert!(outcome.error().unwrap().contains("过期"));

        let outcome = qq
            .deliver(&delivery("c2c:user-1", "m2", 5), &configuration())
            .await;
        assert_eq!(outcome.state(), DeliveryState::Failed);
        assert!(outcome.error().unwrap().contains("1..=4"));

        let outcome = qq
            .deliver(&delivery("chat:unknown", "m3", 1), &configuration())
            .await;
        assert_eq!(outcome.state(), DeliveryState::Failed);
        assert!(state.seen.lock().unwrap().is_empty());
        server.abort();
    }

    struct TestModel;

    impl ModelClient for TestModel {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            Ok(Box::pin(futures::stream::iter(vec![
                Ok(ModelEvent::Text("fixture reply".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }

    async fn fixture_app(directory: &std::path::Path) -> (Arc<App>, ChannelConfiguration) {
        let models = ash_app::Models::from_config(
            serde_json::from_value(json!({
                "providers": { "test": { "api_key": "fixture", "models": { "model": { "protocol": "openai" } } } }
            }))
            .unwrap(),
        )
        .unwrap()
        .with_client("test/model", Arc::new(TestModel))
        .unwrap();
        let app = Arc::new(
            App::open(
                ash_app::AppConfig {
                    data_dir: directory.join("data"),
                    ..Default::default()
                },
                Arc::new(models),
            )
            .await
            .unwrap(),
        );
        let project = app
            .create_project(directory.into(), Some("qq".into()))
            .await
            .unwrap();
        let bot = SessionId::new();
        app.create_bot(CreateBot {
            id: bot,
            project_id: project.id,
            config: BotConfiguration {
                name: "QQ".into(),
                profile: Profile::builtin("bot").unwrap(),
                model: None,
                enabled: false,
            },
        })
        .await
        .unwrap();
        let channel = ChannelConfiguration {
            id: "qq".into(),
            name: "QQ".into(),
            bot_id: bot,
            transport: ChannelTransport::Qq {
                app_id: "app".into(),
                app_secret_env: "ASH_TEST_QQ_SECRET".into(),
            },
            conversation: "group:g1".into(),
            allowed_senders: vec!["member-1".into()],
            enabled: true,
        };
        app.save_channel(channel.clone()).await.unwrap();
        (app, channel)
    }

    async fn create_route_bot(app: &App, template: SessionId) -> SessionId {
        let project_id = app.session(template).await.unwrap().session.project_id;
        let id = SessionId::new();
        app.create_bot(CreateBot {
            id,
            project_id,
            config: BotConfiguration {
                name: "QQ route".into(),
                profile: Profile::builtin("bot").unwrap(),
                model: None,
                enabled: false,
            },
        })
        .await
        .unwrap();
        id
    }

    struct GatewayState {
        connections: AtomicUsize,
        resumed: Semaphore,
        resume_seen: Semaphore,
        allow_replay: Semaphore,
        resumed_seq: Mutex<Option<u64>>,
    }

    async fn gateway_socket(mut socket: WebSocket, state: Arc<GatewayState>) {
        let connection = state.connections.fetch_add(1, Ordering::SeqCst);
        let hello = json!({ "op": 10, "d": { "heartbeat_interval": 1000 } });
        let _ = socket.send(WsMessage::Text(hello.to_string().into())).await;
        let Some(Ok(WsMessage::Text(text))) = socket.recv().await else {
            return;
        };
        let identify: Value = match serde_json::from_str(text.as_str()) {
            Ok(value) => value,
            Err(_) => return,
        };
        if connection == 0 {
            if identify["op"] != 2
                || identify["d"]["token"] != "QQBot token"
                || identify["d"]["intents"] != INTENTS
            {
                return;
            }
            let ready = json!({ "op": 0, "s": 1, "t": "READY", "d": { "session_id": "s1" } });
            let _ = socket.send(WsMessage::Text(ready.to_string().into())).await;
            let event = json!({
                "op": 0,
                "s": 2,
                "t": "GROUP_AT_MESSAGE_CREATE",
                "d": group_event("m1"),
            });
            let _ = socket.send(WsMessage::Text(event.to_string().into())).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            let _ = socket.close().await;
            return;
        }
        if identify["op"] != 6 || identify["d"]["session_id"] != "s1" || identify["d"]["seq"] != 2 {
            return;
        }
        *state.resumed_seq.lock().unwrap() = identify["d"]["seq"].as_u64();
        state.resume_seen.add_permits(1);
        let Ok(permit) = state.allow_replay.acquire().await else {
            return;
        };
        permit.forget();
        let replay = json!({
            "op": 0,
            "s": 3,
            "t": "GROUP_AT_MESSAGE_CREATE",
            "d": group_event("m2"),
        });
        let _ = socket
            .send(WsMessage::Text(replay.to_string().into()))
            .await;
        let c2c = json!({
            "op": 0,
            "s": 4,
            "t": "C2C_MESSAGE_CREATE",
            "d": c2c_event("m3"),
        });
        let _ = socket.send(WsMessage::Text(c2c.to_string().into())).await;
        let mut unbound = group_event("unbound");
        unbound["group_openid"] = json!("unbound");
        let unbound = json!({
            "op": 0, "s": 5, "t": "GROUP_AT_MESSAGE_CREATE", "d": unbound,
        });
        let _ = socket
            .send(WsMessage::Text(unbound.to_string().into()))
            .await;
        let mut added_route = group_event("m4");
        added_route["group_openid"] = json!("g2");
        let added_route = json!({
            "op": 0, "s": 6, "t": "GROUP_AT_MESSAGE_CREATE", "d": added_route,
        });
        let _ = socket
            .send(WsMessage::Text(added_route.to_string().into()))
            .await;
        let resumed = json!({ "op": 0, "s": 7, "t": "RESUMED", "d": "" });
        let _ = socket
            .send(WsMessage::Text(resumed.to_string().into()))
            .await;
        let heartbeat = json!({ "op": 1 });
        let _ = socket
            .send(WsMessage::Text(heartbeat.to_string().into()))
            .await;
        // Observe processing, not merely that the server wrote RESUMED.
        while let Some(Ok(WsMessage::Text(text))) = socket.recv().await {
            let payload: Value = serde_json::from_str(text.as_str()).unwrap();
            if payload["op"] == 1 {
                if payload["d"] == 7 {
                    state.resumed.add_permits(1);
                }
                let ack = json!({ "op": 11 });
                let _ = socket.send(WsMessage::Text(ack.to_string().into())).await;
            }
        }
    }

    async fn websocket(ws: WebSocketUpgrade, State(state): State<Arc<GatewayState>>) -> Response {
        ws.on_upgrade(move |socket| gateway_socket(socket, state))
    }

    #[tokio::test]
    async fn failed_replay_keeps_the_sequence_across_another_routes_metadata_update() {
        let directory = tempfile::tempdir().unwrap();
        let (app, channel) = fixture_app(directory.path()).await;
        let mut c2c_channel = ChannelConfiguration {
            id: "qq-c2c".into(),
            bot_id: create_route_bot(&app, channel.bot_id).await,
            conversation: "c2c:user-1".into(),
            allowed_senders: vec!["user-1".into()],
            ..channel.clone()
        };
        app.save_channel(c2c_channel.clone()).await.unwrap();
        app.shutdown().await.unwrap();
        let (routes_tx, routes) = watch::channel(vec![channel.clone(), c2c_channel.clone()]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(GatewayState {
            connections: AtomicUsize::new(1),
            resumed: Semaphore::new(0),
            resume_seen: Semaphore::new(0),
            allow_replay: Semaphore::new(2),
            resumed_seq: Mutex::new(None),
        });
        let router = Router::new()
            .route("/websocket", get(websocket))
            .with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let gateway = Url::parse(&format!("ws://{address}/websocket")).unwrap();
        let mut session = Some(Session {
            id: "s1".into(),
            seq: Some(2),
        });
        let mut backoff = Backoff::new();
        let stop = CancellationToken::new();
        let end = tokio::time::timeout(
            Duration::from_secs(5),
            connect(
                &app,
                &routes,
                &gateway,
                "token",
                &mut session,
                &mut backoff,
                &stop,
            ),
        )
        .await
        .unwrap();
        assert!(matches!(end, End::Reconnect));
        assert_eq!(session.as_ref().unwrap().seq, Some(2));

        c2c_channel.name = "Renamed while group replay is pending".into();
        routes_tx.send(vec![channel, c2c_channel]).unwrap();
        let end = tokio::time::timeout(
            Duration::from_secs(5),
            connect(
                &app,
                &routes,
                &gateway,
                "token",
                &mut session,
                &mut backoff,
                &stop,
            ),
        )
        .await
        .unwrap();
        assert!(matches!(end, End::Reconnect));
        assert_eq!(session.unwrap().seq, Some(2));
        assert_eq!(*state.resumed_seq.lock().unwrap(), Some(2));
        assert_eq!(state.connections.load(Ordering::SeqCst), 3);
        assert_eq!(state.resume_seen.available_permits(), 2);
        server.abort();
    }

    #[tokio::test]
    async fn identify_deadline_does_not_wait_for_the_next_heartbeat() {
        let directory = tempfile::tempdir().unwrap();
        let (app, channel) = fixture_app(directory.path()).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = Router::new().route(
            "/websocket",
            get(|ws: WebSocketUpgrade| async {
                ws.on_upgrade(|mut socket| async move {
                    let hello = json!({ "op": 10, "d": { "heartbeat_interval": 120000 } });
                    let _ = socket.send(WsMessage::Text(hello.to_string().into())).await;
                    while socket.recv().await.is_some() {}
                })
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let gateway = Url::parse(&format!("ws://{address}/websocket")).unwrap();
        let mut session = None;
        let mut backoff = Backoff::new();
        let stop = CancellationToken::new();
        let started = Instant::now();
        let (_routes_tx, routes) = watch::channel(vec![channel]);
        let end = tokio::time::timeout(
            IDENTIFY_TIMEOUT + Duration::from_secs(5),
            connect(
                &app,
                &routes,
                &gateway,
                "token",
                &mut session,
                &mut backoff,
                &stop,
            ),
        )
        .await
        .unwrap();
        assert!(matches!(end, End::Reconnect));
        assert!(started.elapsed() >= IDENTIFY_TIMEOUT);
        assert!(session.is_none());
        server.abort();
    }

    #[tokio::test]
    async fn gateway_keeps_its_session_and_hot_routes_replays_before_resumed() {
        std::env::set_var("ASH_TEST_QQ_SECRET", "secret");
        let directory = tempfile::tempdir().unwrap();
        let (app, channel) = fixture_app(directory.path()).await;
        let c2c_channel = ChannelConfiguration {
            id: "qq-c2c".into(),
            bot_id: create_route_bot(&app, channel.bot_id).await,
            conversation: "c2c:user-1".into(),
            allowed_senders: vec!["user-1".into()],
            ..channel.clone()
        };
        app.save_channel(c2c_channel.clone()).await.unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(GatewayState {
            connections: AtomicUsize::new(0),
            resumed: Semaphore::new(0),
            resume_seen: Semaphore::new(0),
            allow_replay: Semaphore::new(0),
            resumed_seq: Mutex::new(None),
        });
        let websocket_url = format!("ws://{address}/websocket");
        let router = Router::new()
            .route(
                "/app/getAppAccessToken",
                post(|| async { Json(json!({ "access_token": "token", "expires_in": "7200" })) }),
            )
            .route(
                "/gateway",
                get({
                    let websocket_url = websocket_url.clone();
                    move || {
                        let websocket_url = websocket_url.clone();
                        async move { Json(json!({ "url": websocket_url })) }
                    }
                }),
            )
            .route("/websocket", get(websocket))
            .with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let api = Url::parse(&format!("http://{address}")).unwrap();
        let qq = Qq::at(
            Client::new(),
            api.join("app/getAppAccessToken").unwrap(),
            api,
        );
        let stop = CancellationToken::new();
        let (routes_tx, routes) = watch::channel(vec![channel.clone(), c2c_channel.clone()]);
        let worker = tokio::spawn(run_worker(app.clone(), routes, stop.clone(), qq));

        let permit = tokio::time::timeout(Duration::from_secs(10), state.resume_seen.acquire())
            .await
            .unwrap()
            .unwrap();
        permit.forget();
        let c2c_channel = ChannelConfiguration {
            name: "Renamed during Resume".into(),
            ..c2c_channel
        };
        app.save_channel(c2c_channel.clone()).await.unwrap();
        let added_channel = ChannelConfiguration {
            id: "qq-added".into(),
            bot_id: create_route_bot(&app, channel.bot_id).await,
            conversation: "group:g2".into(),
            ..channel.clone()
        };
        app.save_channel(added_channel.clone()).await.unwrap();
        routes_tx
            .send(vec![channel, c2c_channel, added_channel])
            .unwrap();
        state.allow_replay.add_permits(1);

        let _ = tokio::time::timeout(Duration::from_secs(10), state.resumed.acquire())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(*state.resumed_seq.lock().unwrap(), Some(2));
        assert_eq!(state.connections.load(Ordering::SeqCst), 2);

        let expected = message_input("GROUP_AT_MESSAGE_CREATE", &group_event("m1")).unwrap();
        let receipt = app.receive_channel("qq".into(), expected).await.unwrap();
        assert!(!receipt.fresh);
        let replay = message_input("GROUP_AT_MESSAGE_CREATE", &group_event("m2")).unwrap();
        assert!(
            !app.receive_channel("qq".into(), replay)
                .await
                .unwrap()
                .fresh
        );
        let c2c = message_input("C2C_MESSAGE_CREATE", &c2c_event("m3")).unwrap();
        assert!(
            !app.receive_channel("qq-c2c".into(), c2c)
                .await
                .unwrap()
                .fresh
        );

        let mut added = group_event("m4");
        added["group_openid"] = json!("g2");
        let added = message_input("GROUP_AT_MESSAGE_CREATE", &added).unwrap();
        assert!(
            !app.receive_channel("qq-added".into(), added)
                .await
                .unwrap()
                .fresh
        );

        stop.cancel();
        tokio::time::timeout(Duration::from_secs(5), worker)
            .await
            .unwrap()
            .unwrap();
        server.abort();
    }
}
