//! Native WeChat iLink Bot long polling and text delivery.
//!
//! The native endpoint is the fixed Tencent iLink API. No login flow, token
//! exchange or configurable endpoint is implemented: the operator supplies an
//! existing Bot token through an environment variable. Inbound identity is
//! derived only from the platform message, and the App remains responsible for
//! enforcing the configured conversation and sender.
use crate::channels;
use ash_app::{
    App, ChannelConfiguration, ChannelDelivery, ChannelInput, ChannelTransport, DeliveryOutcome,
};
use ash_core::{AppError, AshError, CancellationToken, Input};
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Deserializer, Serialize};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;

const API: &str = "https://ilinkai.weixin.qq.com";
const APP_ID: &str = "bot";
const DEFAULT_LONGPOLL_MS: u64 = 35_000;
const LONGPOLL_MARGIN: Duration = Duration::from_secs(10);
const MIN_LONGPOLL_MS: u64 = 1_000;
const MAX_LONGPOLL_MS: u64 = 120_000;
const SESSION_PAUSE: Duration = Duration::from_secs(60 * 60);
const RETRY_DELAY: Duration = Duration::from_secs(2);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);
const EMPTY_POLL_DELAY: Duration = Duration::from_secs(1);
const MESSAGE_TYPE_USER: i64 = 1;
const MESSAGE_TYPE_BOT: i64 = 2;
const MESSAGE_STATE_FINISHED: i64 = 2;
const ITEM_TYPE_TEXT: i64 = 1;
const EXTERNAL_ID_BYTES: usize = 512;
const SENDER_BYTES: usize = 256;
const CONVERSATION_BYTES: usize = 512;
const DELIVERY_ID_BYTES: usize = 128;
const DELIVERY_TEXT_BYTES: usize = 64 * 1024;
const REPLY_CONTEXT_BYTES: usize = 16 * 1024;
const CURSOR_BYTES: usize = 16 * 1024;

#[derive(Clone)]
struct Weixin {
    api: Url,
    http: reqwest::Client,
}

impl Weixin {
    fn production() -> Result<Self, reqwest::Error> {
        Ok(Self {
            api: api_url(),
            http: channels::production_client()?,
        })
    }

    #[cfg(test)]
    fn at(api: Url) -> Self {
        assert!(api
            .host_str()
            .and_then(|host| host.parse::<std::net::IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback()));
        Self {
            api,
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(30))
                .build()
                .unwrap(),
        }
    }

    /// Long poll for one batch and return the next durable cursor. A timeout is
    /// an expected empty poll; every other failure is classified for the loop.
    async fn updates(
        &self,
        token: &str,
        cursor: Option<&str>,
        timeout: Duration,
    ) -> Result<Updates, PollFailure> {
        let url = self
            .endpoint(&["ilink", "bot", "getupdates"])
            .map_err(|_| PollFailure::fatal("微信 getupdates 地址无效"))?;
        let response = self
            .signed(url, token)
            .timeout(timeout)
            .json(&UpdatesRequest {
                get_updates_buf: cursor.unwrap_or_default(),
                base_info: base_info(),
            })
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    PollFailure::retry("微信长轮询超时")
                } else {
                    PollFailure::retry("无法连接微信 Bot 服务")
                }
            })?;
        let status = response.status();
        let payload = channels::response_json::<UpdatesResponse>(response)
            .await
            .ok();
        if !status.is_success() {
            return Err(classify_updates(status, payload.as_ref()));
        }
        let Some(payload) = payload else {
            return Err(PollFailure::retry("微信 getupdates 响应无法识别"));
        };
        if let Some(error) = payload.error() {
            if error.code == -14 {
                return Err(PollFailure::retry_after("微信账号会话暂停", SESSION_PAUSE));
            }
            return Err(PollFailure::retry(error.message));
        }
        let cursor = payload.get_updates_buf.filter(|cursor| !cursor.is_empty());
        if cursor
            .as_ref()
            .is_some_and(|cursor| cursor.len() > CURSOR_BYTES)
        {
            return Err(PollFailure::fatal("微信 getupdates 游标超过本地限制"));
        }
        Ok(Updates {
            messages: payload.msgs,
            cursor,
            timeout: longpoll_timeout(payload.longpolling_timeout_ms),
        })
    }

    /// Send one claimed delivery as a text message. The delivery id is the
    /// platform `client_id`; the reply context belongs to the original input.
    async fn deliver(
        &self,
        delivery: &ChannelDelivery,
        configuration: &ChannelConfiguration,
    ) -> DeliveryOutcome {
        let ChannelTransport::Weixin { bot_token_env, .. } = &configuration.transport else {
            return failed("channel is not a Weixin channel");
        };
        let token = match token_from_env(bot_token_env) {
            Ok(token) => token,
            Err(error) => return failed(error),
        };
        if let Err(error) = delivery_constraints(delivery) {
            return failed(error);
        }
        let Ok(url) = self.endpoint(&["ilink", "bot", "sendmessage"]) else {
            return failed("微信 sendmessage 地址无效");
        };
        let body = SendRequest {
            msg: OutgoingMessage {
                from_user_id: "",
                to_user_id: &delivery.conversation,
                client_id: &delivery.id,
                message_type: MESSAGE_TYPE_BOT,
                message_state: MESSAGE_STATE_FINISHED,
                context_token: delivery
                    .reply_context
                    .as_deref()
                    .filter(|context| !context.is_empty()),
                item_list: vec![OutgoingItem {
                    kind: ITEM_TYPE_TEXT,
                    text_item: TextItemRef {
                        text: &delivery.text,
                    },
                }],
            },
            base_info: base_info(),
        };
        let response = self.signed(url, &token).json(&body).send().await;
        let response = match response {
            Ok(response) => response,
            Err(_) => return unknown("无法连接微信 Bot 服务，发送结果未知"),
        };
        let status = response.status();
        let payload = channels::response_json::<SendResponse>(response).await.ok();
        if !status.is_success() {
            return classify_send(status, payload.as_ref());
        }
        match payload {
            Some(payload) => match payload.error() {
                Some(error) => failed(error.message),
                None => {
                    DeliveryOutcome::sent(payload.receipt().unwrap_or_else(|| delivery.id.clone()))
                }
            },
            None => unknown("微信 sendmessage 响应无法识别，发送结果未知"),
        }
    }

    fn endpoint(&self, segments: &[&str]) -> Result<Url, ()> {
        let mut url = self.api.clone();
        url.path_segments_mut()
            .map_err(|_| ())?
            .extend(segments.iter().copied());
        Ok(url)
    }

    fn signed(&self, url: Url, token: &str) -> reqwest::RequestBuilder {
        self.http
            .post(url)
            .header("AuthorizationType", "ilink_bot_token")
            .bearer_auth(token)
            .header("X-WECHAT-UIN", wechat_uin())
            .header("iLink-App-Id", APP_ID)
            .header("iLink-App-ClientVersion", client_version())
    }
}

fn api_url() -> Url {
    Url::parse(API).expect("the built-in Weixin API URL is valid")
}

/// Send one claimed delivery through the fixed official endpoint.
pub(crate) async fn deliver(
    client: &reqwest::Client,
    delivery: &ChannelDelivery,
    channel: &ChannelConfiguration,
) -> DeliveryOutcome {
    Weixin {
        api: api_url(),
        http: client.clone(),
    }
    .deliver(delivery, channel)
    .await
}

fn token_from_env(name: &str) -> Result<String, String> {
    let value =
        std::env::var(name).map_err(|_| format!("微信 Bot token 环境变量 {name} 未设置"))?;
    let value = value.trim();
    if value.is_empty() {
        return Err(format!("微信 Bot token 环境变量 {name} 为空"));
    }
    Ok(value.to_owned())
}

fn wechat_uin() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    let value = u32::try_from(hasher.finish() & u64::from(u32::MAX)).unwrap_or_default();
    STANDARD.encode(value.to_string())
}

fn client_version() -> String {
    let mut parts = env!("CARGO_PKG_VERSION")
        .split('.')
        .map(|part| part.parse::<u32>().unwrap_or_default());
    let major = parts.next().unwrap_or_default() & 0xFF;
    let minor = parts.next().unwrap_or_default() & 0xFF;
    let patch = parts.next().unwrap_or_default() & 0xFF;
    (major << 16 | minor << 8 | patch).to_string()
}

fn base_info() -> BaseInfo {
    BaseInfo {
        channel_version: env!("CARGO_PKG_VERSION"),
        bot_agent: format!("Ash/{}", env!("CARGO_PKG_VERSION")),
    }
}

fn longpoll_timeout(milliseconds: Option<u64>) -> Duration {
    let poll = milliseconds
        .filter(|milliseconds| *milliseconds > 0)
        .unwrap_or(DEFAULT_LONGPOLL_MS)
        .clamp(MIN_LONGPOLL_MS, MAX_LONGPOLL_MS);
    Duration::from_millis(poll) + LONGPOLL_MARGIN
}

fn delivery_constraints(delivery: &ChannelDelivery) -> Result<(), String> {
    if delivery.conversation.is_empty() || delivery.conversation.len() > CONVERSATION_BYTES {
        return Err("微信回复目标无效".into());
    }
    if delivery.id.is_empty() || delivery.id.len() > DELIVERY_ID_BYTES {
        return Err("微信回复标识无效".into());
    }
    if delivery.text.trim().is_empty() {
        return Err("微信回复内容为空".into());
    }
    if delivery.text.len() > DELIVERY_TEXT_BYTES {
        return Err("微信回复内容超过 64 KiB".into());
    }
    if delivery
        .reply_context
        .as_ref()
        .is_some_and(|context| context.len() > REPLY_CONTEXT_BYTES)
    {
        return Err("微信回复上下文超过本地限制".into());
    }
    Ok(())
}

fn failed(error: impl Into<String>) -> DeliveryOutcome {
    DeliveryOutcome::failed(error)
}

fn unknown(error: impl Into<String>) -> DeliveryOutcome {
    DeliveryOutcome::unknown(error)
}

fn classify_send(status: StatusCode, payload: Option<&SendResponse>) -> DeliveryOutcome {
    let detail = payload
        .and_then(SendResponse::error)
        .map(|error| error.message);
    if status.as_u16() == 408 {
        return unknown("微信 sendmessage 超时，发送结果未知");
    }
    if status.is_client_error() {
        return failed(detail.unwrap_or_else(|| format!("微信拒绝发送（HTTP {status}）")));
    }
    unknown(
        detail
            .unwrap_or_else(|| format!("微信 sendmessage 服务异常（HTTP {status}），发送结果未知")),
    )
}

fn classify_updates(status: StatusCode, payload: Option<&UpdatesResponse>) -> PollFailure {
    if payload
        .and_then(UpdatesResponse::error)
        .is_some_and(|error| error.code == -14)
    {
        return PollFailure::retry_after("微信账号会话暂停", SESSION_PAUSE);
    }
    let detail = payload
        .and_then(UpdatesResponse::error)
        .map(|error| error.message);
    if status.as_u16() == 408 || status.as_u16() == 429 {
        return PollFailure::retry(
            detail.unwrap_or_else(|| format!("微信 getupdates 暂时失败（HTTP {status}）")),
        );
    }
    if status.is_client_error() {
        return PollFailure::fatal(
            detail.unwrap_or_else(|| format!("微信拒绝 getupdates 请求（HTTP {status}）")),
        );
    }
    PollFailure::retry(
        detail.unwrap_or_else(|| format!("微信 getupdates 服务异常（HTTP {status}）")),
    )
}

#[derive(Serialize)]
struct UpdatesRequest<'a> {
    get_updates_buf: &'a str,
    base_info: BaseInfo,
}

#[derive(Serialize)]
struct BaseInfo {
    channel_version: &'static str,
    bot_agent: String,
}

#[derive(Serialize)]
struct SendRequest<'a> {
    msg: OutgoingMessage<'a>,
    base_info: BaseInfo,
}

#[derive(Serialize)]
struct OutgoingMessage<'a> {
    from_user_id: &'static str,
    to_user_id: &'a str,
    client_id: &'a str,
    message_type: i64,
    message_state: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_token: Option<&'a str>,
    item_list: Vec<OutgoingItem<'a>>,
}

#[derive(Serialize)]
struct OutgoingItem<'a> {
    #[serde(rename = "type")]
    kind: i64,
    text_item: TextItemRef<'a>,
}

#[derive(Serialize)]
struct TextItemRef<'a> {
    text: &'a str,
}

#[derive(Deserialize)]
struct UpdatesResponse {
    #[serde(default)]
    ret: Option<i64>,
    #[serde(default)]
    errcode: Option<i64>,
    #[serde(default)]
    errmsg: Option<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    msgs: Vec<PlatformMessage>,
    #[serde(default)]
    get_updates_buf: Option<String>,
    #[serde(default)]
    longpolling_timeout_ms: Option<u64>,
}

impl UpdatesResponse {
    fn error(&self) -> Option<ApiError> {
        api_error(self.ret, self.errcode, self.errmsg.as_deref())
    }
}

#[derive(Deserialize)]
struct SendResponse {
    #[serde(default)]
    ret: Option<i64>,
    #[serde(default)]
    errcode: Option<i64>,
    #[serde(default)]
    errmsg: Option<String>,
    #[serde(default)]
    message_id: Option<PlatformId>,
}

impl SendResponse {
    fn error(&self) -> Option<ApiError> {
        api_error(self.ret, self.errcode, self.errmsg.as_deref())
    }

    fn receipt(&self) -> Option<String> {
        self.message_id.as_ref().and_then(PlatformId::canonical)
    }
}

struct ApiError {
    code: i64,
    message: String,
}

fn api_error(ret: Option<i64>, errcode: Option<i64>, errmsg: Option<&str>) -> Option<ApiError> {
    // Session expiry can be nested under a generic `ret: -1` failure.
    let code = if ret == Some(-14) || errcode == Some(-14) {
        -14
    } else {
        ret.filter(|code| *code != 0)
            .or_else(|| errcode.filter(|code| *code != 0))?
    };
    let detail = errmsg.unwrap_or_default().trim();
    let message = if detail.is_empty() {
        format!("微信 Bot 服务返回错误（{code}）")
    } else {
        format!("微信 Bot 服务返回错误（{code}: {detail}）")
    };
    Some(ApiError { code, message })
}

#[derive(Deserialize)]
struct PlatformMessage {
    #[serde(default)]
    message_id: Option<PlatformId>,
    #[serde(default)]
    from_user_id: Option<String>,
    #[serde(default)]
    to_user_id: Option<String>,
    #[serde(default)]
    group_id: Option<String>,
    #[serde(default)]
    message_type: Option<i64>,
    #[serde(default, deserialize_with = "null_as_empty")]
    item_list: Vec<PlatformItem>,
    #[serde(default)]
    context_token: Option<String>,
}

#[derive(Deserialize)]
struct PlatformItem {
    #[serde(default, rename = "type")]
    kind: i64,
    #[serde(default)]
    text_item: Option<PlatformText>,
    #[serde(default)]
    msg_id: Option<PlatformId>,
}

#[derive(Deserialize)]
struct PlatformText {
    #[serde(default)]
    text: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PlatformId {
    Text(String),
    Number(serde_json::Number),
}

impl PlatformId {
    fn canonical(&self) -> Option<String> {
        match self {
            Self::Text(value) => {
                let value = value.trim();
                (!value.is_empty()).then(|| value.to_owned())
            }
            Self::Number(value) if value.is_i64() || value.is_u64() => Some(value.to_string()),
            Self::Number(_) => None,
        }
    }
}

fn null_as_empty<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<Vec<T>>::deserialize(deserializer).map(Option::unwrap_or_default)
}

fn incoming_message(message: PlatformMessage, bot_id: &str) -> Option<ChannelInput> {
    if message.message_type != Some(MESSAGE_TYPE_USER) {
        return None;
    }
    // The official client treats these updates as direct messages. A group
    // update cannot be routed safely with one configured conversation, so it
    // is deliberately skipped rather than answered in the wrong place.
    if message
        .group_id
        .as_deref()
        .is_some_and(|group| !group.is_empty())
    {
        return None;
    }
    if let Some(recipient) = message
        .to_user_id
        .as_deref()
        .filter(|recipient| !recipient.is_empty())
    {
        if recipient.len() > SENDER_BYTES || (!bot_id.is_empty() && recipient != bot_id) {
            return None;
        }
    }
    let sender = message
        .from_user_id
        .as_deref()
        .and_then(|sender| bounded(sender, SENDER_BYTES))?
        .to_owned();
    let external_id = message
        .message_id
        .as_ref()
        .and_then(PlatformId::canonical)
        .or_else(|| {
            message
                .item_list
                .iter()
                .find_map(|item| item.msg_id.as_ref().and_then(PlatformId::canonical))
        })
        .and_then(|id| bounded(&id, EXTERNAL_ID_BYTES).map(ToOwned::to_owned))?;
    let text = text_only(&message.item_list)?;
    let reply_context = match message
        .context_token
        .filter(|context| !context.trim().is_empty())
    {
        Some(context) if context.len() <= REPLY_CONTEXT_BYTES => Some(context),
        Some(_) => return None,
        None => None,
    };
    let input = Input::user(text);
    input.validate().ok()?;
    Some(ChannelInput {
        external_id,
        conversation: sender.clone(),
        sender,
        reply_context,
        input,
    })
}

/// Only a message whose items are all text is accepted. Attachments, voice,
/// tool items and mixed text-plus-attachment messages are skipped because the
/// native adapter cannot pass their content to the Agent.
fn text_only(items: &[PlatformItem]) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for item in items {
        if item.kind != ITEM_TYPE_TEXT {
            return None;
        }
        let text = item.text_item.as_ref()?.text.as_deref()?.trim();
        if !text.is_empty() {
            parts.push(text);
        }
    }
    let text = parts.join("\n");
    (!text.is_empty()).then_some(text)
}

fn bounded(value: &str, limit: usize) -> Option<&str> {
    (!value.is_empty() && value.len() <= limit).then_some(value)
}

struct Updates {
    messages: Vec<PlatformMessage>,
    cursor: Option<String>,
    timeout: Duration,
}

#[derive(Debug)]
enum PollFailure {
    Retry {
        message: String,
        delay: Option<Duration>,
    },
    Fatal(String),
}

impl PollFailure {
    fn retry(message: impl Into<String>) -> Self {
        Self::Retry {
            message: message.into(),
            delay: None,
        }
    }

    fn retry_after(message: impl Into<String>, delay: Duration) -> Self {
        Self::Retry {
            message: message.into(),
            delay: Some(delay),
        }
    }

    fn fatal(message: impl Into<String>) -> Self {
        Self::Fatal(message.into())
    }
}

#[derive(Default)]
struct Backoff {
    delay: Option<Duration>,
}

impl Backoff {
    fn next(&mut self) -> Duration {
        let delay = self.delay.unwrap_or(RETRY_DELAY);
        self.delay = Some((delay * 2).min(MAX_RETRY_DELAY));
        delay
    }

    fn reset(&mut self) {
        self.delay = None;
    }
}

async fn wait(stop: &CancellationToken, duration: Duration) -> bool {
    tokio::select! {
        _ = stop.cancelled() => false,
        _ = tokio::time::sleep(duration) => true,
    }
}

/// Poll one account for all its active conversation bindings. The host owns
/// worker lifecycle; the cursor advances only after the whole batch is durable.
pub(crate) async fn receive(
    app: Arc<App>,
    routes: watch::Receiver<Vec<ChannelConfiguration>>,
    stop: CancellationToken,
) {
    match Weixin::production() {
        Ok(weixin) => run_receive(app, routes, stop, weixin).await,
        Err(_) => {
            tracing::error!("cannot initialize Weixin HTTP client; receiver disabled");
            stop.cancelled().await;
        }
    }
}

async fn run_receive(
    app: Arc<App>,
    routes: watch::Receiver<Vec<ChannelConfiguration>>,
    stop: CancellationToken,
    weixin: Weixin,
) {
    let Some(first) = routes.borrow().first().cloned() else {
        return;
    };
    let ChannelTransport::Weixin {
        bot_token_env,
        bot_id,
    } = &first.transport
    else {
        return;
    };
    let Some(account_id) = first.transport.account_id() else {
        return;
    };
    let token = match token_from_env(bot_token_env) {
        Ok(token) => token,
        Err(error) => {
            tracing::error!(account = %account_id, %error, "Weixin receiver disabled");
            stop.cancelled().await;
            return;
        }
    };
    let mut backoff = Backoff::default();
    let mut cursor = loop {
        let result = tokio::select! {
            _ = stop.cancelled() => return,
            result = app.account_cursor(account_id.clone()) => result,
        };
        match result {
            Ok(cursor) => break cursor,
            Err(error) => {
                tracing::warn!(account = %account_id, %error, "cannot read Weixin cursor");
                if !wait(&stop, backoff.next()).await {
                    return;
                }
            }
        }
    };
    let mut timeout = longpoll_timeout(None);
    loop {
        let result = tokio::select! {
            _ = stop.cancelled() => return,
            result = weixin.updates(&token, cursor.as_deref(), timeout) => result,
        };
        let updates = match result {
            Ok(updates) => updates,
            Err(PollFailure::Retry { message, delay }) => {
                tracing::warn!(account = %account_id, %message, "Weixin getupdates failed");
                let delay = delay.unwrap_or_else(|| backoff.next());
                if !wait(&stop, delay).await {
                    return;
                }
                continue;
            }
            Err(PollFailure::Fatal(message)) => {
                tracing::error!(account = %account_id, %message, "Weixin receiver disabled");
                stop.cancelled().await;
                return;
            }
        };
        let had_messages = !updates.messages.is_empty();
        let mut interrupted = false;
        for message in updates.messages {
            if stop.is_cancelled() {
                return;
            }
            let Some(input) = incoming_message(message, bot_id) else {
                tracing::debug!(account = %account_id, "skipping unsupported Weixin update");
                continue;
            };
            let channel = routes
                .borrow()
                .iter()
                .find(|channel| channel.conversation == input.conversation)
                .cloned();
            let Some(channel) = channel else {
                tracing::debug!(account = %account_id, "skipping unbound Weixin conversation");
                continue;
            };
            match app.receive_channel(channel.id.clone(), input).await {
                Ok(_) => {}
                Err(AshError::App(AppError::Forbidden)) => {
                    tracing::debug!(channel = %channel.id, "skipping unauthorized Weixin input");
                }
                Err(error) => {
                    tracing::warn!(channel = %channel.id, %error, "cannot persist Weixin input");
                    interrupted = true;
                    break;
                }
            }
        }
        if interrupted {
            if !wait(&stop, backoff.next()).await {
                return;
            }
            continue;
        }
        if let Some(next) = updates.cursor {
            if cursor.as_deref() != Some(next.as_str()) {
                loop {
                    let result = tokio::select! {
                        _ = stop.cancelled() => return,
                        result = app.set_account_cursor(
                            account_id.clone(), cursor.clone(), next.clone(),
                        ) => result,
                    };
                    match result {
                        Ok(()) => {
                            cursor = Some(next);
                            break;
                        }
                        Err(AshError::App(AppError::Conflict)) => {
                            tracing::error!(
                                account = %account_id,
                                "Weixin cursor changed concurrently; receiver disabled"
                            );
                            stop.cancelled().await;
                            return;
                        }
                        Err(error) => {
                            tracing::warn!(
                                account = %account_id,
                                %error,
                                "cannot advance Weixin cursor"
                            );
                            if !wait(&stop, backoff.next()).await {
                                return;
                            }
                        }
                    }
                }
            }
        } else if !had_messages && !wait(&stop, EMPTY_POLL_DELAY).await {
            return;
        }
        backoff.reset();
        timeout = updates.timeout;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_app::DeliveryState;
    use axum::{extract::State, http::HeaderMap, routing::post, Router};
    use serde_json::{json, Value};
    use std::sync::Mutex;

    #[derive(Clone)]
    struct Seen {
        path: String,
        authorization: Option<String>,
        authorization_type: Option<String>,
        app_id: Option<String>,
        client_version: Option<String>,
        uin: Option<String>,
        body: Value,
    }

    async fn fake_weixin(
        payload: Value,
    ) -> (Url, tokio::task::JoinHandle<()>, Arc<Mutex<Vec<Seen>>>) {
        fake_response(StatusCode::OK, payload).await
    }

    async fn fake_response(
        status: StatusCode,
        payload: Value,
    ) -> (Url, tokio::task::JoinHandle<()>, Arc<Mutex<Vec<Seen>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let send_payload = payload.clone();
        let updates_payload = payload;
        let app = Router::new()
            .route(
                "/ilink/bot/sendmessage",
                post(
                    move |State(seen): State<Arc<Mutex<Vec<Seen>>>>,
                          headers: HeaderMap,
                          body: axum::Json<Value>| {
                        let payload = send_payload.clone();
                        async move {
                            seen.lock()
                                .unwrap()
                                .push(Seen::new("sendmessage", &headers, body.0));
                            (status, axum::Json(payload))
                        }
                    },
                ),
            )
            .route(
                "/ilink/bot/getupdates",
                post(
                    move |State(seen): State<Arc<Mutex<Vec<Seen>>>>,
                          headers: HeaderMap,
                          body: axum::Json<Value>| {
                        let payload = updates_payload.clone();
                        async move {
                            seen.lock()
                                .unwrap()
                                .push(Seen::new("getupdates", &headers, body.0));
                            (status, axum::Json(payload))
                        }
                    },
                ),
            )
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (
            Url::parse(&format!("http://{address}")).unwrap(),
            handle,
            seen,
        )
    }

    impl Seen {
        fn new(path: &str, headers: &HeaderMap, body: Value) -> Self {
            Self {
                path: path.into(),
                authorization: header(headers, "authorization"),
                authorization_type: header(headers, "authorizationtype"),
                app_id: header(headers, "ilink-app-id"),
                client_version: header(headers, "ilink-app-clientversion"),
                uin: header(headers, "x-wechat-uin"),
                body,
            }
        }
    }

    fn header(headers: &HeaderMap, name: &str) -> Option<String> {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned)
    }

    fn configuration(env: &str) -> ChannelConfiguration {
        ChannelConfiguration {
            id: "channel".into(),
            name: "Weixin".into(),
            bot_id: ash_core::SessionId::new(),
            transport: ChannelTransport::Weixin {
                bot_token_env: env.into(),
                bot_id: "bot-user-id".into(),
            },
            conversation: "wxid_user".into(),
            allowed_senders: vec!["wxid_user".into()],
            enabled: true,
        }
    }

    fn delivery() -> ChannelDelivery {
        ChannelDelivery {
            id: "delivery-id".into(),
            channel_id: "channel".into(),
            input_id: ash_core::MessageId::new(),
            external_id: "message-1".into(),
            conversation: "wxid_user".into(),
            reply_context: Some("context-token".into()),
            sequence: 1,
            text: "answer".into(),
            state: DeliveryState::Sending,
            attempts: 1,
            receipt: None,
            error: None,
        }
    }

    fn message(value: Value, bot_id: &str) -> Option<ChannelInput> {
        incoming_message(serde_json::from_value(value).unwrap(), bot_id)
    }

    fn text_message(text: &str) -> Value {
        json!({
            "message_id": 1234567890123456789_u64,
            "from_user_id": "wxid_user",
            "to_user_id": "bot-user-id",
            "message_type": 1,
            "context_token": "context-token",
            "item_list": [{ "type": 1, "text_item": { "text": text } }]
        })
    }

    #[test]
    fn user_text_is_canonicalized_and_keeps_its_reply_context() {
        let input = message(text_message(" hello "), "bot-user-id").unwrap();
        assert_eq!(input.external_id, "1234567890123456789");
        assert_eq!(input.conversation, "wxid_user");
        assert_eq!(input.sender, "wxid_user");
        assert_eq!(input.reply_context.as_deref(), Some("context-token"));
        assert_eq!(input.input.text(), "hello");

        let mut string_id = text_message("hello");
        string_id["message_id"] = json!(" 12345 ");
        let input = message(string_id, "bot-user-id").unwrap();
        assert_eq!(input.external_id, "12345");
    }

    #[test]
    fn bot_group_attachment_and_mismatched_recipient_messages_are_skipped() {
        let mut bot = text_message("hello");
        bot["message_type"] = json!(2);
        assert!(message(bot, "bot-user-id").is_none());

        let mut group = text_message("hello");
        group["group_id"] = json!("group-1");
        assert!(message(group, "bot-user-id").is_none());

        let mut image = text_message("hello");
        image["item_list"] = json!([{ "type": 2, "image_item": {} }]);
        assert!(message(image, "bot-user-id").is_none());

        let mut mixed = text_message("hello");
        mixed["item_list"] = json!([
            { "type": 1, "text_item": { "text": "hello" } },
            { "type": 2, "image_item": {} }
        ]);
        assert!(message(mixed, "bot-user-id").is_none());

        let mut foreign = text_message("hello");
        foreign["to_user_id"] = json!("another-bot");
        assert!(message(foreign, "bot-user-id").is_none());

        let mut empty = text_message("   ");
        empty["item_list"] = json!([{ "type": 1, "text_item": { "text": "  " } }]);
        assert!(message(empty, "bot-user-id").is_none());
    }

    #[test]
    fn missing_message_id_falls_back_to_the_item_id() {
        let mut value = text_message("hello");
        value.as_object_mut().unwrap().remove("message_id");
        value["item_list"][0]["msg_id"] = json!(987);
        assert_eq!(message(value, "bot-user-id").unwrap().external_id, "987");
    }

    #[test]
    fn malformed_or_oversized_reply_context_is_skipped() {
        let mut too_long = text_message("hello");
        too_long["context_token"] = json!("x".repeat(REPLY_CONTEXT_BYTES + 1));
        assert!(message(too_long, "bot-user-id").is_none());
    }

    #[tokio::test]
    async fn long_poll_uses_the_fixed_route_cursor_and_official_headers() {
        std::env::set_var("ASH_TEST_WEIXIN_TOKEN", "server-token");
        let (api, server, seen) = fake_weixin(json!({
            "ret": 0,
            "msgs": [],
            "get_updates_buf": "next-cursor",
            "longpolling_timeout_ms": 1000
        }))
        .await;
        let weixin = Weixin::at(api);
        let updates = weixin
            .updates("server-token", Some("cursor"), Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(updates.cursor.as_deref(), Some("next-cursor"));
        assert_eq!(updates.timeout, Duration::from_secs(11));
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen[0].path, "getupdates");
        assert_eq!(
            seen[0].authorization.as_deref(),
            Some("Bearer server-token")
        );
        assert_eq!(
            seen[0].authorization_type.as_deref(),
            Some("ilink_bot_token")
        );
        assert_eq!(seen[0].app_id.as_deref(), Some("bot"));
        assert_eq!(seen[0].body["get_updates_buf"], "cursor");
        assert_eq!(seen[0].body["base_info"]["bot_agent"], "Ash/0.1.0");
        assert!(seen[0].client_version.is_some());
        let uin = STANDARD.decode(seen[0].uin.as_deref().unwrap()).unwrap();
        assert!(String::from_utf8(uin)
            .unwrap()
            .bytes()
            .all(|byte| byte.is_ascii_digit()));
        server.abort();
    }

    #[tokio::test]
    async fn account_pause_is_retried_after_the_documented_interval() {
        let (api, server, _) =
            fake_weixin(json!({ "ret": -1, "errcode": -14, "errmsg": "paused" })).await;
        let weixin = Weixin::at(api);
        match weixin
            .updates("server-token", None, Duration::from_secs(2))
            .await
        {
            Err(PollFailure::Retry {
                delay: Some(delay), ..
            }) => assert_eq!(delay, SESSION_PAUSE),
            _ => panic!("expected a fixed retry delay"),
        }
        server.abort();
    }

    #[tokio::test]
    async fn send_uses_delivery_id_as_client_id_and_reports_the_platform_receipt() {
        std::env::set_var("ASH_TEST_WEIXIN_SEND_TOKEN", "server-token");
        let (api, server, seen) = fake_weixin(json!({ "ret": 0, "message_id": 987654321 })).await;
        let weixin = Weixin::at(api);
        let outcome = weixin
            .deliver(&delivery(), &configuration("ASH_TEST_WEIXIN_SEND_TOKEN"))
            .await;
        assert_eq!(outcome.state(), DeliveryState::Sent);
        assert_eq!(outcome.receipt(), Some("987654321"));
        let seen = seen.lock().unwrap().clone();
        let request = &seen[0];
        assert_eq!(request.path, "sendmessage");
        assert_eq!(
            request.authorization.as_deref(),
            Some("Bearer server-token")
        );
        let message = &request.body["msg"];
        assert_eq!(message["from_user_id"], "");
        assert_eq!(message["to_user_id"], "wxid_user");
        assert_eq!(message["client_id"], "delivery-id");
        assert_eq!(message["message_type"], 2);
        assert_eq!(message["message_state"], 2);
        assert_eq!(message["context_token"], "context-token");
        assert_eq!(message["item_list"][0]["type"], 1);
        assert_eq!(message["item_list"][0]["text_item"]["text"], "answer");
        server.abort();
    }

    #[tokio::test]
    async fn known_rejects_are_failed_and_ambiguous_sends_are_unknown() {
        std::env::set_var("ASH_TEST_WEIXIN_SEND_TOKEN", "server-token");
        let (api, server, _) = fake_weixin(json!({ "ret": 40001, "errmsg": "rejected" })).await;
        let weixin = Weixin::at(api);
        let outcome = weixin
            .deliver(&delivery(), &configuration("ASH_TEST_WEIXIN_SEND_TOKEN"))
            .await;
        assert_eq!(outcome.state(), DeliveryState::Failed);
        server.abort();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        // A 500 response is ambiguous, while a 400 response is a known reject.
        let reject = Router::new().route(
            "/ilink/bot/sendmessage",
            post(|| async {
                (
                    StatusCode::BAD_REQUEST,
                    axum::Json(json!({ "errmsg": "bad" })),
                )
            }),
        );
        let reject_server =
            tokio::spawn(async move { axum::serve(listener, reject).await.unwrap() });
        let weixin = Weixin::at(Url::parse(&format!("http://{address}")).unwrap());
        let outcome = weixin
            .deliver(&delivery(), &configuration("ASH_TEST_WEIXIN_SEND_TOKEN"))
            .await;
        assert_eq!(outcome.state(), DeliveryState::Failed);
        reject_server.abort();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let ambiguous = Router::new().route(
            "/ilink/bot/sendmessage",
            post(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        );
        let ambiguous_server =
            tokio::spawn(async move { axum::serve(listener, ambiguous).await.unwrap() });
        let weixin = Weixin::at(Url::parse(&format!("http://{address}")).unwrap());
        let outcome = weixin
            .deliver(&delivery(), &configuration("ASH_TEST_WEIXIN_SEND_TOKEN"))
            .await;
        assert_eq!(outcome.state(), DeliveryState::Unknown);
        ambiguous_server.abort();
    }

    #[tokio::test]
    async fn a_missing_or_empty_token_never_calls_the_platform() {
        std::env::remove_var("ASH_TEST_WEIXIN_MISSING_TOKEN");
        let weixin = Weixin::production().unwrap();
        let outcome = weixin
            .deliver(&delivery(), &configuration("ASH_TEST_WEIXIN_MISSING_TOKEN"))
            .await;
        assert_eq!(outcome.state(), DeliveryState::Failed);

        std::env::set_var("ASH_TEST_WEIXIN_EMPTY_TOKEN", "  ");
        let outcome = weixin
            .deliver(&delivery(), &configuration("ASH_TEST_WEIXIN_EMPTY_TOKEN"))
            .await;
        assert_eq!(outcome.state(), DeliveryState::Failed);
    }

    #[tokio::test]
    async fn empty_or_oversized_text_is_rejected_without_network_io() {
        std::env::set_var("ASH_TEST_WEIXIN_SEND_TOKEN", "server-token");
        let weixin = Weixin::production().unwrap();
        let mut empty = delivery();
        empty.text = "  ".into();
        assert_eq!(
            weixin
                .deliver(&empty, &configuration("ASH_TEST_WEIXIN_SEND_TOKEN"))
                .await
                .state(),
            DeliveryState::Failed
        );
        let mut oversized = delivery();
        oversized.text = "x".repeat(DELIVERY_TEXT_BYTES + 1);
        assert_eq!(
            weixin
                .deliver(&oversized, &configuration("ASH_TEST_WEIXIN_SEND_TOKEN"))
                .await
                .state(),
            DeliveryState::Failed
        );
    }

    #[test]
    fn request_timeout_has_a_floor_and_a_margin() {
        assert_eq!(
            longpoll_timeout(Some(0)),
            Duration::from_millis(DEFAULT_LONGPOLL_MS) + LONGPOLL_MARGIN
        );
        assert_eq!(
            longpoll_timeout(Some(500)),
            Duration::from_millis(MIN_LONGPOLL_MS) + LONGPOLL_MARGIN
        );
        assert_eq!(
            longpoll_timeout(Some(MAX_LONGPOLL_MS + 1)),
            Duration::from_millis(MAX_LONGPOLL_MS) + LONGPOLL_MARGIN
        );
    }

    #[test]
    fn missing_ret_is_not_an_error_but_a_nonzero_code_is() {
        let success: SendResponse = serde_json::from_value(json!({ "message_id": "abc" })).unwrap();
        assert!(success.error().is_none());
        assert_eq!(success.receipt().as_deref(), Some("abc"));

        let failure: SendResponse =
            serde_json::from_value(json!({ "ret": 1, "errmsg": "no" })).unwrap();
        assert!(failure.error().is_some());
    }

    struct TestModel;

    impl ash_core::ModelClient for TestModel {
        fn stream(
            &self,
            _: ash_core::ModelRequest,
        ) -> Result<ash_core::ModelStream, ash_core::ProtocolError> {
            Ok(Box::pin(futures::stream::iter([
                Ok(ash_core::ModelEvent::Text("fixture".into())),
                Ok(ash_core::ModelEvent::Stop(ash_core::StopReason::EndTurn)),
            ])))
        }
    }

    async fn fixture_app(directory: &std::path::Path) -> (Arc<App>, ChannelConfiguration) {
        let models = ash_app::Models::from_config(
            serde_json::from_value(json!({
                "providers": { "test": { "api_key": "fixture", "models": {
                    "model": { "protocol": "openai" }
                } } }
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
        let project = app.create_project(directory.into(), None).await.unwrap();
        let channel = configuration("ASH_TEST_WEIXIN_RECEIVE_TOKEN");
        app.create_bot(ash_app::CreateBot {
            id: channel.bot_id,
            project_id: project.id,
            config: ash_app::BotConfiguration {
                name: "Weixin".into(),
                profile: ash_agent::Profile::builtin("bot").unwrap(),
                model: None,
                enabled: true,
            },
        })
        .await
        .unwrap();
        app.save_channel(channel.clone()).await.unwrap();
        (app, channel)
    }

    async fn create_route_bot(app: &App, template: ash_core::SessionId) -> ash_core::SessionId {
        let project_id = app.session(template).await.unwrap().session.project_id;
        let id = ash_core::SessionId::new();
        app.create_bot(ash_app::CreateBot {
            id,
            project_id,
            config: ash_app::BotConfiguration {
                name: "Weixin route".into(),
                profile: ash_agent::Profile::builtin("bot").unwrap(),
                model: None,
                enabled: true,
            },
        })
        .await
        .unwrap();
        id
    }

    async fn until(mut condition: impl AsyncFnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !condition().await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_shared_account_routes_each_conversation_and_commits_only_the_complete_batch() {
        std::env::set_var("ASH_TEST_WEIXIN_RECEIVE_TOKEN", "server-token");
        let directory = tempfile::tempdir().unwrap();
        let (app, first) = fixture_app(directory.path()).await;
        let account = first.transport.account_id().unwrap();
        let mut second = first.clone();
        second.id = "second".into();
        second.bot_id = create_route_bot(&app, first.bot_id).await;
        second.conversation = "wxid_second".into();
        second.allowed_senders = vec!["wxid_second".into()];
        // Simulate a disable racing the host's already-created route snapshot.
        second.enabled = false;
        app.save_channel(second.clone()).await.unwrap();
        let mut other = text_message("second");
        other["message_id"] = json!(2);
        other["from_user_id"] = json!("wxid_second");
        other["context_token"] = json!("second-context");
        let mut unbound = text_message("unbound");
        unbound["message_id"] = json!(3);
        unbound["from_user_id"] = json!("wxid_unbound");
        let (api, server, seen) = fake_weixin(json!({
            "ret": 0,
            "msgs": [text_message("first"), other.clone(), unbound],
            "get_updates_buf": "complete-batch"
        }))
        .await;
        let stop = CancellationToken::new();
        let (_routes_tx, routes_rx) = watch::channel(vec![first.clone(), second.clone()]);
        let worker = tokio::spawn(run_receive(
            app.clone(),
            routes_rx,
            stop.clone(),
            Weixin::at(api),
        ));
        // A second poll proves the first batch was attempted and retried.
        until(async || seen.lock().unwrap().len() >= 2).await;
        assert_eq!(app.account_cursor(account.clone()).await.unwrap(), None);
        second.enabled = true;
        app.save_channel(second.clone()).await.unwrap();
        until(async || {
            app.account_cursor(account.clone())
                .await
                .unwrap()
                .as_deref()
                == Some("complete-batch")
        })
        .await;
        stop.cancel();
        worker.await.unwrap();
        let duplicate_first = app
            .receive_channel(
                first.id.clone(),
                message(text_message("first"), "bot-user-id").unwrap(),
            )
            .await
            .unwrap();
        assert!(!duplicate_first.fresh);
        let duplicate = app
            .receive_channel(second.id.clone(), message(other, "bot-user-id").unwrap())
            .await
            .unwrap();
        assert!(
            !duplicate.fresh,
            "second conversation must already be durable"
        );
        app.delete_channel(first.id).await.unwrap();
        app.delete_channel(second.id).await.unwrap();
        assert_eq!(
            app.account_cursor(account).await.unwrap().as_deref(),
            Some("complete-batch")
        );
        server.abort();
    }

    #[tokio::test]
    async fn route_updates_preserve_the_inflight_poll_and_account_cursor() {
        std::env::set_var("ASH_TEST_WEIXIN_RECEIVE_TOKEN", "server-token");
        let directory = tempfile::tempdir().unwrap();
        let (app, mut first) = fixture_app(directory.path()).await;
        let account = first.transport.account_id().unwrap();
        app.set_account_cursor(account.clone(), None, "before-update".into())
            .await
            .unwrap();
        let mut second = first.clone();
        second.id = "new-route".into();
        second.bot_id = create_route_bot(&app, first.bot_id).await;
        second.conversation = "wxid_second".into();
        second.allowed_senders = vec!["wxid_second".into()];
        let mut incoming = text_message("new route");
        incoming["message_id"] = json!(2);
        incoming["from_user_id"] = json!("wxid_second");
        let mut unknown = text_message("unknown");
        unknown["message_id"] = json!(3);
        unknown["from_user_id"] = json!("wxid_unbound");
        let payload = json!({
            "ret": 0,
            "msgs": [text_message("removed route"), incoming.clone(), unknown],
            "get_updates_buf": "after-update"
        });
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let gate = release.clone();
        let router = Router::new().route(
            "/ilink/bot/getupdates",
            post(move |body: axum::Json<Value>| {
                let seen = seen.clone();
                let gate = gate.clone();
                let payload = payload.clone();
                async move {
                    seen.lock().unwrap().push(body.0);
                    gate.acquire().await.unwrap().forget();
                    axum::Json(payload)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let (routes_tx, routes_rx) = watch::channel(vec![first.clone()]);
        let stop = CancellationToken::new();
        let worker = tokio::spawn(run_receive(
            app.clone(),
            routes_rx,
            stop.clone(),
            Weixin::at(api),
        ));
        until(async || !requests.lock().unwrap().is_empty()).await;

        first.name = "Renamed without reconnecting".into();
        app.save_channel(first.clone()).await.unwrap();
        routes_tx.send(vec![first.clone()]).unwrap();
        app.save_channel(second.clone()).await.unwrap();
        app.delete_channel(first.id).await.unwrap();
        routes_tx.send(vec![second.clone()]).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!worker.is_finished());
        assert_eq!(
            requests.lock().unwrap().len(),
            1,
            "route updates must not restart a poll"
        );
        release.add_permits(1);
        until(async || requests.lock().unwrap().len() == 2).await;
        stop.cancel();
        worker.await.unwrap();

        assert_eq!(
            requests.lock().unwrap()[0]["get_updates_buf"],
            "before-update"
        );
        assert_eq!(
            requests.lock().unwrap()[1]["get_updates_buf"],
            "after-update"
        );
        assert_eq!(
            app.account_cursor(account).await.unwrap().as_deref(),
            Some("after-update")
        );
        let duplicate = app
            .receive_channel(second.id, message(incoming, "bot-user-id").unwrap())
            .await
            .unwrap();
        assert!(
            !duplicate.fresh,
            "the in-flight response must use the updated routes"
        );
        server.abort();
    }

    #[tokio::test]
    async fn fatal_authentication_waits_for_cancellation_without_repolling() {
        std::env::set_var("ASH_TEST_WEIXIN_RECEIVE_TOKEN", "server-token");
        let directory = tempfile::tempdir().unwrap();
        let (app, channel) = fixture_app(directory.path()).await;
        let (api, server, seen) = fake_response(StatusCode::UNAUTHORIZED, json!({})).await;
        let stop = CancellationToken::new();
        let (_routes_tx, routes_rx) = watch::channel(vec![channel]);
        let worker = tokio::spawn(run_receive(app, routes_rx, stop.clone(), Weixin::at(api)));
        until(async || !seen.lock().unwrap().is_empty()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!worker.is_finished());
        assert_eq!(seen.lock().unwrap().len(), 1);
        stop.cancel();
        tokio::time::timeout(Duration::from_secs(1), worker)
            .await
            .unwrap()
            .unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn missing_token_keeps_the_worker_disabled_until_cancelled() {
        let directory = tempfile::tempdir().unwrap();
        let (app, mut channel) = fixture_app(directory.path()).await;
        channel.transport = ChannelTransport::Weixin {
            bot_id: "bot-user-id".into(),
            bot_token_env: "ASH_TEST_WEIXIN_RECEIVER_MISSING_TOKEN".into(),
        };
        std::env::remove_var("ASH_TEST_WEIXIN_RECEIVER_MISSING_TOKEN");
        let (api, server, seen) = fake_weixin(json!({ "ret": 0 })).await;
        let stop = CancellationToken::new();
        let (_routes_tx, routes_rx) = watch::channel(vec![channel]);
        let worker = tokio::spawn(run_receive(app, routes_rx, stop.clone(), Weixin::at(api)));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!worker.is_finished());
        assert!(seen.lock().unwrap().is_empty());
        stop.cancel();
        tokio::time::timeout(Duration::from_secs(1), worker)
            .await
            .unwrap()
            .unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn cancellation_interrupts_an_inflight_long_poll() {
        std::env::set_var("ASH_TEST_WEIXIN_RECEIVE_TOKEN", "server-token");
        let directory = tempfile::tempdir().unwrap();
        let (app, channel) = fixture_app(directory.path()).await;
        let started = Arc::new(tokio::sync::Notify::new());
        let signal = started.clone();
        let router = Router::new().route(
            "/ilink/bot/getupdates",
            post(move || {
                let signal = signal.clone();
                async move {
                    signal.notify_one();
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    axum::Json(json!({ "ret": 0 }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let stop = CancellationToken::new();
        let (_routes_tx, routes_rx) = watch::channel(vec![channel]);
        let worker = tokio::spawn(run_receive(app, routes_rx, stop.clone(), Weixin::at(api)));
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap();
        stop.cancel();
        tokio::time::timeout(Duration::from_secs(1), worker)
            .await
            .unwrap()
            .unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn oversized_platform_responses_are_not_accepted() {
        let (api, server, _) = fake_weixin(json!({
            "ret": 0, "padding": "x".repeat(64 * 1024)
        }))
        .await;
        let weixin = Weixin::at(api);
        assert!(matches!(
            weixin.updates("token", None, Duration::from_secs(2)).await,
            Err(PollFailure::Retry { .. })
        ));
        server.abort();
    }

    #[test]
    fn session_pause_has_priority_in_either_business_error_field() {
        for (ret, errcode) in [
            (Some(-14), None),
            (Some(-1), Some(-14)),
            (Some(-14), Some(-1)),
        ] {
            assert_eq!(api_error(ret, errcode, None).unwrap().code, -14);
        }
        let payload: UpdatesResponse = serde_json::from_value(json!({
            "ret": -1, "errcode": -14
        }))
        .unwrap();
        assert!(matches!(
            classify_updates(StatusCode::FORBIDDEN, Some(&payload)),
            PollFailure::Retry {
                delay: Some(SESSION_PAUSE),
                ..
            }
        ));
    }

    #[test]
    fn client_version_uses_the_documented_packed_shape() {
        // 0.1.0 packs as 0x00000100.
        assert_eq!(client_version(), "256");
    }
}
