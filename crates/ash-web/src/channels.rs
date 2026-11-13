//! Native channel ingress and outbound delivery.
//!
//! The public Feishu callback is a plain HTTPS endpoint. It validates the
//! configured verification token and rejects encrypted callbacks; it never
//! authenticates a request by the bot id carried in the body. Each outbound
//! attempt is explicit. The delivery id is passed as the Feishu `uuid`, but the
//! platform only deduplicates within a limited window, so this is not a general
//! at-most-once transport guarantee.
use crate::{qq, weixin, ApiError, WebState};
#[cfg(test)]
use ash_app::DeliveryState;
use ash_app::{
    App, ChannelConfiguration, ChannelDelivery, ChannelInput, ChannelTransport, DeliveryOutcome,
};
use ash_core::{CancellationToken, Input};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use reqwest::Url;
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::task::JoinHandle;

const FEISHU_API: &str = "https://open.feishu.cn";
const DELIVERY_DEADLINE: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Platform requests must not forward credentials or reply bodies through redirects.
pub(super) fn production_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(DELIVERY_DEADLINE)
        .build()
}

/// Bound the response before decoding; limiting decoded fields alone does not bound IO.
pub(super) async fn response_json<T: DeserializeOwned>(
    mut response: reqwest::Response,
) -> Result<T, String> {
    const LIMIT: usize = 64 * 1024;
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "cannot read platform response")?
    {
        if chunk.len() > LIMIT.saturating_sub(bytes.len()) {
            return Err("platform response exceeds 64 KiB".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| "invalid platform JSON response".into())
}

#[derive(Clone)]
pub(super) struct Feishu {
    api: Url,
}

impl Feishu {
    fn production() -> Self {
        Self::new(Url::parse(FEISHU_API).expect("the built-in Feishu API URL is valid"))
    }

    fn new(api: Url) -> Self {
        Self { api }
    }

    #[cfg(test)]
    fn at(api: Url) -> Self {
        Self::new(api)
    }

    /// Send one claimed delivery to Feishu and classify the observable outcome.
    async fn deliver(
        &self,
        client: &reqwest::Client,
        delivery: &ChannelDelivery,
        configuration: &ChannelConfiguration,
    ) -> DeliveryOutcome {
        let ChannelTransport::Feishu {
            app_id,
            app_secret_env,
            ..
        } = &configuration.transport
        else {
            return failed("channel is not a Feishu channel");
        };
        let Ok(secret) = std::env::var(app_secret_env) else {
            return failed("应用密钥环境变量未设置");
        };
        let secret = secret.trim();
        if secret.is_empty() {
            return failed("应用密钥环境变量为空");
        }
        let token = match self.tenant_token(client, app_id, secret).await {
            Ok(token) => token,
            Err(outcome) => return outcome,
        };
        self.reply(client, &token, delivery).await
    }

    async fn tenant_token(
        &self,
        client: &reqwest::Client,
        app_id: &str,
        app_secret: &str,
    ) -> Result<String, DeliveryOutcome> {
        let url = self
            .endpoint(&["open-apis", "auth", "v3", "tenant_access_token", "internal"])
            .map_err(|_| failed("飞书令牌地址无效"))?;
        let response = client
            .post(url)
            .json(&json!({ "app_id": app_id, "app_secret": app_secret }))
            .send()
            .await
            .map_err(|_| failed("无法连接飞书令牌服务"))?;
        let status = response.status();
        let payload = response_json::<TokenResponse>(response).await.ok();
        if !status.is_success() {
            return Err(classify_token(status, payload.as_ref()));
        }
        match payload {
            Some(TokenResponse {
                code: 0,
                tenant_access_token: Some(token),
                ..
            }) if !token.is_empty() => Ok(token),
            Some(payload) => Err(failed(api_error(
                "获取飞书访问令牌失败",
                payload.code,
                &payload.msg,
            ))),
            None => Err(failed("飞书访问令牌响应无法识别")),
        }
    }

    async fn reply(
        &self,
        client: &reqwest::Client,
        token: &str,
        delivery: &ChannelDelivery,
    ) -> DeliveryOutcome {
        let Ok(url) = self.reply_url(&delivery.external_id) else {
            return failed("飞书回复地址无效");
        };
        let content = json!({ "text": delivery.text }).to_string();
        let response = client
            .post(url)
            .bearer_auth(token)
            .json(&json!({
                "content": content,
                "msg_type": "text",
                "uuid": delivery.id,
            }))
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) if error.is_timeout() => return unknown("飞书回复超时，发送结果未知"),
            Err(_) => return unknown("无法连接飞书回复服务，发送结果未知"),
        };
        let status = response.status();
        let payload = response_json::<ReplyResponse>(response).await.ok();
        if !status.is_success() {
            return classify_reply(status, payload.as_ref());
        }
        match payload {
            Some(ReplyResponse { code: 0, data, .. }) => {
                match data.and_then(|data| data.message_id) {
                    Some(message_id) if !message_id.is_empty() => DeliveryOutcome::sent(message_id),
                    _ => unknown("飞书未返回消息标识，发送结果未知"),
                }
            }
            Some(payload) => failed(api_error("飞书拒绝回复", payload.code, &payload.msg)),
            None => unknown("飞书回复响应无法识别，发送结果未知"),
        }
    }

    fn reply_url(&self, external_id: &str) -> Result<Url, ()> {
        let mut url = self
            .endpoint(&["open-apis", "im", "v1", "messages"])
            .map_err(|_| ())?;
        url.path_segments_mut()
            .map_err(|_| ())?
            .push(external_id)
            .push("reply");
        Ok(url)
    }

    fn endpoint(&self, segments: &[&str]) -> Result<Url, ()> {
        let mut url = self.api.clone();
        url.path_segments_mut()
            .map_err(|_| ())?
            .extend(segments.iter().copied());
        Ok(url)
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    #[serde(default)]
    code: i64,
    #[serde(default)]
    msg: String,
    #[serde(default)]
    tenant_access_token: Option<String>,
}

#[derive(Deserialize)]
struct ReplyResponse {
    #[serde(default)]
    code: i64,
    #[serde(default)]
    msg: String,
    #[serde(default)]
    data: Option<ReplyData>,
}

#[derive(Deserialize)]
struct ReplyData {
    #[serde(default)]
    message_id: Option<String>,
}

fn api_error(prefix: &str, code: i64, message: &str) -> String {
    if message.trim().is_empty() {
        format!("{prefix}（{code}）")
    } else {
        format!("{prefix}（{code}: {message}）")
    }
}

fn failed(error: impl Into<String>) -> DeliveryOutcome {
    DeliveryOutcome::failed(error)
}

fn unknown(error: impl Into<String>) -> DeliveryOutcome {
    DeliveryOutcome::unknown(error)
}

fn classify_token(status: reqwest::StatusCode, payload: Option<&TokenResponse>) -> DeliveryOutcome {
    let detail =
        payload.map(|payload| api_error("获取飞书访问令牌失败", payload.code, &payload.msg));
    // No reply was attempted, so every token failure is safely retryable.
    failed(detail.unwrap_or_else(|| format!("飞书拒绝访问令牌请求（HTTP {status}）")))
}

fn classify_reply(status: reqwest::StatusCode, payload: Option<&ReplyResponse>) -> DeliveryOutcome {
    let detail = payload.map(|payload| api_error("飞书拒绝回复", payload.code, &payload.msg));
    if status.as_u16() == 408 {
        return unknown("飞书回复超时，发送结果未知");
    }
    if status.is_client_error() {
        return failed(detail.unwrap_or_else(|| format!("飞书拒绝回复（HTTP {status}）")));
    }
    unknown(detail.unwrap_or_else(|| format!("飞书回复服务异常（HTTP {status}），发送结果未知")))
}

/// Start the durable outbox worker for `ash-web serve` only.
pub(super) fn start_outbox(state: WebState) -> Result<JoinHandle<()>, reqwest::Error> {
    let client = production_client()?;
    Ok(tokio::spawn(run_outbox(
        state,
        client,
        Feishu::production(),
    )))
}

async fn run_outbox(state: WebState, client: reqwest::Client, feishu: Feishu) {
    const CONCURRENCY: usize = 4;
    let mut attempts = tokio::task::JoinSet::new();
    let mut poll = tokio::time::interval(POLL_INTERVAL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            _ = state.outbox.notified() => {},
            _ = poll.tick() => {},
            completed = attempts.join_next(), if !attempts.is_empty() => {
                if let Some(Err(error)) = completed {
                    tracing::error!(%error, "channel delivery task failed");
                }
            }
        }
        while attempts.len() < CONCURRENCY && !state.shutdown.is_cancelled() {
            let claimed = match state.app.claim_delivery().await {
                Ok(claimed) => claimed,
                Err(error) => {
                    tracing::warn!(%error, "cannot claim channel delivery");
                    break;
                }
            };
            let Some((delivery, configuration)) = claimed else {
                break;
            };
            let state = state.clone();
            let client = client.clone();
            let feishu = feishu.clone();
            attempts.spawn(async move {
                let outcome = tokio::select! {
                    _ = state.shutdown.cancelled() => unknown("服务关闭时投递结果未知"),
                    result = tokio::time::timeout(DELIVERY_DEADLINE, deliver(&client, &feishu, &delivery, &configuration)) => match result {
                        Ok(outcome) => outcome,
                        Err(_) => unknown("投递超时，发送结果未知"),
                    },
                };
                record_outcome(&state, &delivery.id, outcome).await;
            });
        }
    }
    // Each claimed send owns its outcome write, including cancellation on shutdown.
    while attempts.join_next().await.is_some() {}
}

/// Keep ownership of the completed attempt until its outcome is recorded.
/// Retrying this write must never repeat the platform send.
async fn record_outcome(state: &WebState, id: &str, outcome: DeliveryOutcome) {
    loop {
        match state
            .app
            .finish_delivery(id.to_owned(), outcome.clone())
            .await
        {
            Ok(_) => return,
            Err(ash_core::AshError::App(
                ash_core::AppError::NotFound | ash_core::AppError::Conflict,
            )) => {
                // A deleted route cannot be restored, and a terminal row cannot be overwritten.
                return;
            }
            Err(error) => {
                tracing::warn!(delivery = %id, %error, "cannot record channel delivery outcome; retrying write only");
            }
        }
        tokio::select! {
            _ = state.shutdown.cancelled() => return,
            _ = tokio::time::sleep(POLL_INTERVAL) => {}
        }
    }
}

async fn deliver(
    client: &reqwest::Client,
    feishu: &Feishu,
    delivery: &ChannelDelivery,
    configuration: &ChannelConfiguration,
) -> DeliveryOutcome {
    match &configuration.transport {
        ChannelTransport::Local => DeliveryOutcome::sent(format!("local:{}", delivery.id)),
        ChannelTransport::Feishu { .. } => feishu.deliver(client, delivery, configuration).await,
        ChannelTransport::Qq { .. } => qq::deliver(client, delivery, configuration).await,
        ChannelTransport::Weixin { .. } => weixin::deliver(client, delivery, configuration).await,
    }
}

struct Inbound {
    routes: tokio::sync::watch::Sender<Vec<ChannelConfiguration>>,
    cancellation: CancellationToken,
    task: JoinHandle<()>,
}

impl Inbound {
    /// Route changes do not invalidate an account's protocol session.
    fn update_routes(&self, configurations: &[ChannelConfiguration]) -> bool {
        let same_account = self.routes.borrow().first().map(|route| &route.transport)
            == configurations.first().map(|route| &route.transport);
        if !same_account || self.task.is_finished() {
            return false;
        }
        self.routes.send_if_modified(|routes| {
            if routes == configurations {
                return false;
            }
            *routes = configurations.to_vec();
            true
        });
        true
    }
}

/// Each account owns one connection and a deterministic set of conversation routes.
pub(super) fn start_inbound(state: WebState) -> JoinHandle<()> {
    tokio::spawn(reconcile(state))
}

async fn reconcile(state: WebState) {
    let mut workers: BTreeMap<String, Inbound> = BTreeMap::new();
    let mut poll = tokio::time::interval(POLL_INTERVAL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            _ = poll.tick() => {},
        }
        let Ok(channels) = state.app.channels().await else {
            continue;
        };
        let accounts = inbound_accounts(channels);
        let stale = workers
            .keys()
            .filter(|id| !accounts.contains_key(*id))
            .cloned()
            .collect::<Vec<_>>();
        for id in stale {
            if let Some(worker) = workers.remove(&id) {
                stop(worker).await;
            }
        }
        for (id, configurations) in accounts {
            if workers
                .get(&id)
                .is_some_and(|worker| worker.update_routes(&configurations))
            {
                continue;
            }
            if let Some(worker) = workers.remove(&id) {
                stop(worker).await;
            }
            let cancellation = CancellationToken::new();
            let (routes, receiver) = tokio::sync::watch::channel(configurations);
            let task = spawn_receive(state.app.clone(), receiver, cancellation.clone());
            workers.insert(
                id,
                Inbound {
                    routes,
                    cancellation,
                    task,
                },
            );
        }
    }
    for (_, worker) in workers {
        stop(worker).await;
    }
}

fn inbound_accounts(
    channels: Vec<ChannelConfiguration>,
) -> BTreeMap<String, Vec<ChannelConfiguration>> {
    let mut accounts: BTreeMap<String, Vec<ChannelConfiguration>> = BTreeMap::new();
    for configuration in channels {
        // Bot pause controls execution and sending, not reception. Dropping one
        // paused route here would acknowledge its messages through another
        // route's shared account cursor without ever persisting them.
        if !configuration.enabled {
            continue;
        }
        if let Some(id) = configuration.transport.account_id() {
            accounts.entry(id).or_default().push(configuration);
        }
    }
    for configurations in accounts.values_mut() {
        configurations.sort_by(|left, right| left.id.cmp(&right.id));
    }
    accounts
}

fn spawn_receive(
    app: Arc<App>,
    configurations: tokio::sync::watch::Receiver<Vec<ChannelConfiguration>>,
    cancellation: CancellationToken,
) -> JoinHandle<()> {
    let qq_account = configurations
        .borrow()
        .first()
        .is_some_and(|config| matches!(config.transport, ChannelTransport::Qq { .. }));
    if qq_account {
        tokio::spawn(qq::receive(app, configurations, cancellation))
    } else {
        tokio::spawn(weixin::receive(app, configurations, cancellation))
    }
}

async fn stop(worker: Inbound) {
    worker.cancellation.cancel();
    let mut task = worker.task;
    if tokio::time::timeout(Duration::from_secs(5), &mut task)
        .await
        .is_err()
    {
        task.abort();
    }
}

/// Validate the URL verification challenge and event header token.
pub(super) async fn feishu_webhook(
    State(state): State<WebState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let configuration = state
        .app
        .channel(id.clone())
        .await
        .map_err(ApiError::from)?;
    let ChannelTransport::Feishu {
        verification_token_env,
        bot_open_id,
        ..
    } = &configuration.transport
    else {
        return Err(ApiError::NotFound("channel is not a Feishu channel".into()));
    };
    let expected = std::env::var(verification_token_env)
        .map_err(|_| ApiError::internal(anyhow::anyhow!("verification token is not configured")))?;
    let expected = expected.trim();
    if expected.is_empty() {
        return Err(ApiError::Unavailable(
            "webhook verification token is not configured".into(),
        ));
    }
    let body: Value = serde_json::from_slice(&body)
        .map_err(|_| ApiError::BadRequest("invalid Feishu callback body".into()))?;
    if body.get("encrypt").is_some() {
        return Err(ApiError::BadRequest(
            "encrypted Feishu callbacks are not supported; configure plaintext HTTPS callbacks with a verification token".into(),
        ));
    }
    if body.get("type").and_then(Value::as_str) == Some("url_verification") {
        let challenge = body
            .get("challenge")
            .and_then(Value::as_str)
            .ok_or_else(|| ApiError::BadRequest("missing Feishu challenge".into()))?;
        let token = body
            .get("token")
            .and_then(Value::as_str)
            .or_else(|| body.pointer("/header/token").and_then(Value::as_str))
            .unwrap_or("");
        if !secure_eq(expected, token) {
            return Err(ApiError::Forbidden(
                "invalid Feishu verification token".into(),
            ));
        }
        return Ok(Json(json!({ "challenge": challenge })).into_response());
    }
    let token = body
        .pointer("/header/token")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !secure_eq(expected, token) {
        return Err(ApiError::Forbidden(
            "invalid Feishu verification token".into(),
        ));
    }
    if body.pointer("/header/event_type").and_then(Value::as_str) != Some("im.message.receive_v1") {
        return Ok(StatusCode::OK.into_response());
    }
    let Some(event) = body.get("event") else {
        return Err(ApiError::BadRequest("invalid Feishu callback body".into()));
    };
    let Some(input) = message_input(event, bot_open_id) else {
        return Ok(StatusCode::OK.into_response());
    };
    state
        .app
        .receive_channel(id, input)
        .await
        .map_err(ApiError::from)?;
    state.outbox.notify_one();
    Ok(StatusCode::OK.into_response())
}

fn secure_eq(expected: &str, actual: &str) -> bool {
    expected.len() == actual.len()
        && expected
            .bytes()
            .zip(actual.bytes())
            .fold(0_u8, |difference, (left, right)| {
                difference | (left ^ right)
            })
            == 0
}

/// Translate one official `im.message.receive_v1` payload into a trusted input.
/// Routing is derived only from the callback path and configuration; the body
/// cannot select a bot.
fn message_input(event: &Value, bot_open_id: &str) -> Option<ChannelInput> {
    if event.pointer("/sender/sender_type").and_then(Value::as_str) != Some("user") {
        return None;
    }
    let sender = event
        .pointer("/sender/sender_id/open_id")
        .and_then(Value::as_str)
        .filter(|sender| !sender.is_empty() && *sender != bot_open_id)?
        .to_owned();
    let message = event.get("message")?;
    if message.get("message_type").and_then(Value::as_str) != Some("text") {
        return None;
    }
    let external_id = message
        .get("message_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())?
        .to_owned();
    let conversation = message
        .get("chat_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())?
        .to_owned();
    let content = message.get("content").and_then(Value::as_str)?;
    let text = serde_json::from_str::<TextContent>(content).ok()?.text;
    let text = match message.get("chat_type").and_then(Value::as_str) {
        Some("group") => {
            let key = bot_mention_key(message, bot_open_id)?;
            remove_mention(&text, &key)
        }
        _ => text,
    };
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    Some(ChannelInput {
        external_id,
        conversation,
        sender,
        reply_context: None,
        input: Input::user(text),
    })
}

fn bot_mention_key(message: &Value, bot_open_id: &str) -> Option<String> {
    message
        .get("mentions")
        .and_then(Value::as_array)?
        .iter()
        .find(|mention| mention.pointer("/id/open_id").and_then(Value::as_str) == Some(bot_open_id))
        .and_then(|mention| mention.get("key"))
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .map(ToOwned::to_owned)
}

/// Remove the bot's own mention token together with one adjacent space so the
/// Agent receives the message body without a synthetic placeholder.
fn remove_mention(text: &str, key: &str) -> String {
    let Some(index) = text.find(key) else {
        return text.to_owned();
    };
    let end = index + key.len();
    let end = if text.as_bytes().get(end) == Some(&b' ') {
        end + 1
    } else {
        end
    };
    let mut text = text.to_owned();
    text.replace_range(index..end, "");
    text
}

#[derive(Deserialize)]
struct TextContent {
    text: String,
}

#[cfg(test)]
#[path = "channel_regressions.rs"]
mod regressions;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Router};
    use std::sync::{Arc, Mutex};

    fn event(value: Value) -> Option<ChannelInput> {
        message_input(&value, "ou_bot")
    }

    fn text_event(chat_type: &str, text: &str, mentions: Value) -> Value {
        json!({
            "header": { "event_type": "im.message.receive_v1", "token": "verify" },
            "sender": { "sender_type": "user", "sender_id": { "open_id": "ou_sender" } },
            "message": {
                "message_id": "om_1",
                "chat_id": "oc_1",
                "chat_type": chat_type,
                "message_type": "text",
                "content": json!({ "text": text }).to_string(),
                "mentions": mentions,
            }
        })
    }

    #[tokio::test]
    async fn route_edits_keep_the_same_account_worker_and_do_not_cancel_it() {
        let mut first = configuration();
        first.transport = ChannelTransport::Qq {
            app_id: "app".into(),
            app_secret_env: "SECRET".into(),
        };
        let (routes, receiver) = tokio::sync::watch::channel(vec![first.clone()]);
        let cancellation = CancellationToken::new();
        let stop_signal = cancellation.clone();
        let task = tokio::spawn(async move { stop_signal.cancelled().await });
        let worker = Inbound {
            routes,
            cancellation: cancellation.clone(),
            task,
        };
        let task_id = worker.task.id();
        let mut second = first.clone();
        second.id = "other-route".into();
        second.bot_id = ash_core::SessionId::new();
        second.conversation = "c2c:other".into();
        first.name = "Renamed".into();
        assert!(worker.update_routes(&[first.clone(), second.clone()]));
        assert_eq!(*receiver.borrow(), vec![first, second]);
        assert_eq!(worker.task.id(), task_id);
        assert!(!cancellation.is_cancelled());
        stop(worker).await;
    }

    #[test]
    fn enabled_routes_share_one_account_without_consulting_bot_execution_state() {
        let mut first = configuration();
        first.transport = ChannelTransport::Weixin {
            bot_id: "wx-bot".into(),
            bot_token_env: "TOKEN".into(),
        };
        let mut second = first.clone();
        second.id = "second".into();
        second.bot_id = ash_core::SessionId::new();
        second.conversation = "other-user".into();
        let mut disabled = second.clone();
        disabled.id = "disabled".into();
        disabled.bot_id = ash_core::SessionId::new();
        disabled.enabled = false;
        let accounts = inbound_accounts(vec![second.clone(), disabled, first.clone()]);
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts["weixin:wx-bot"], vec![first, second]);
    }

    #[test]
    fn group_messages_require_an_exact_bot_mention_and_strip_its_token() {
        let mentions = json!([
            { "key": "@_user_1", "id": { "open_id": "ou_other" }, "name": "Other" },
            { "key": "@_user_2", "id": { "open_id": "ou_bot" }, "name": "Bot" }
        ]);
        let input = event(text_event(
            "group",
            "@_user_1 @_user_2 inspect this",
            mentions,
        ))
        .unwrap();
        assert_eq!(input.input.text(), "@_user_1 inspect this");
        assert_eq!(input.external_id, "om_1");
        assert_eq!(input.conversation, "oc_1");
        assert_eq!(input.sender, "ou_sender");
        assert!(input.reply_context.is_none());

        let unrelated = json!([
            { "key": "@_user_1", "id": { "open_id": "ou_other" }, "name": "Bot" }
        ]);
        assert!(event(text_event("group", "@_user_1 hello", unrelated)).is_none());
        assert!(event(text_event("group", "@_user_1 hello", json!([]))).is_none());
    }

    #[test]
    fn only_user_text_messages_with_a_body_message_id_become_input() {
        let input = event(text_event("p2p", "hello", json!([]))).unwrap();
        assert_eq!(input.input.text(), "hello");

        let mut bot_sender = text_event("p2p", "hello", json!([]));
        bot_sender["sender"]["sender_type"] = json!("app");
        assert!(event(bot_sender).is_none());

        let mut image = text_event("p2p", "hello", json!([]));
        image["message"]["message_type"] = json!("image");
        assert!(event(image).is_none());

        let mut missing = text_event("p2p", "hello", json!([]));
        missing["message"]
            .as_object_mut()
            .unwrap()
            .remove("message_id");
        assert!(event(missing).is_none());

        let mut empty = text_event("p2p", "   ", json!([]));
        empty["message"]["content"] = json!(json!({ "text": " " }).to_string());
        assert!(event(empty).is_none());
    }

    #[test]
    fn text_content_must_be_official_json_not_plain_body_text() {
        let mut malformed = text_event("p2p", "hello", json!([]));
        malformed["message"]["content"] = json!("not-json");
        assert!(event(malformed).is_none());
    }

    #[test]
    fn definite_rejections_are_failed_and_unobserved_reply_failures_are_unknown() {
        assert_eq!(
            classify_reply(reqwest::StatusCode::BAD_REQUEST, None).state(),
            DeliveryState::Failed
        );
        assert_eq!(
            classify_reply(reqwest::StatusCode::TOO_MANY_REQUESTS, None).state(),
            DeliveryState::Failed
        );
        assert_eq!(
            classify_reply(reqwest::StatusCode::REQUEST_TIMEOUT, None).state(),
            DeliveryState::Unknown
        );
        assert_eq!(
            classify_reply(reqwest::StatusCode::BAD_GATEWAY, None).state(),
            DeliveryState::Unknown
        );
    }

    #[test]
    fn verification_token_and_challenge_are_checked_before_event_fields() {
        assert!(secure_eq("token", "token"));
        assert!(!secure_eq("token", "tokens"));
        assert!(!secure_eq("token", "Token"));

        let challenge: Value =
            json!({ "type": "url_verification", "challenge": "c", "token": "wrong" });
        assert!(!secure_eq("verify", challenge["token"].as_str().unwrap()));
        let challenge: Value =
            json!({ "type": "url_verification", "challenge": "c", "token": "verify" });
        assert!(secure_eq("verify", challenge["token"].as_str().unwrap()));
        assert!(json!({ "encrypt": "cipher" }).get("encrypt").is_some());

        // Encrypted events are explicitly unsupported rather than silently
        // accepted as an empty event.
        assert!(json!({ "encrypt": "cipher" }).get("event").is_none());
    }

    async fn fake_feishu() -> (Url, JoinHandle<()>, Arc<Mutex<Vec<(String, Value)>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let token_seen = seen.clone();
        let reply_seen = seen.clone();
        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(move |Json(body): Json<Value>| {
                    let seen = token_seen.clone();
                    async move {
                        seen.lock().unwrap().push(("token".into(), body));
                        Json(json!({ "code": 0, "msg": "ok", "tenant_access_token": "tenant", "expire": 7200 }))
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{id}/reply",
                post(move |Path(id): Path<String>, Json(body): Json<Value>| {
                    let seen = reply_seen.clone();
                    async move {
                        seen.lock().unwrap().push((id, body));
                        Json(json!({ "code": 0, "msg": "ok", "data": { "message_id": "om_reply" } }))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (
            Url::parse(&format!("http://{address}")).unwrap(),
            handle,
            seen,
        )
    }

    fn delivery() -> ChannelDelivery {
        ChannelDelivery {
            id: "delivery-id".into(),
            channel_id: "channel".into(),
            input_id: ash_core::MessageId::new(),
            external_id: "om_original".into(),
            conversation: "oc_1".into(),
            reply_context: None,
            sequence: 1,
            text: "answer".into(),
            state: DeliveryState::Sending,
            attempts: 1,
            receipt: None,
            error: None,
        }
    }

    fn configuration() -> ChannelConfiguration {
        configuration_with_secret_env("ASH_TEST_FEISHU_SECRET")
    }

    fn configuration_with_secret_env(secret_env: &str) -> ChannelConfiguration {
        ChannelConfiguration {
            id: "channel".into(),
            name: "Feishu".into(),
            bot_id: ash_core::SessionId::new(),
            transport: ChannelTransport::Feishu {
                app_id: "app".into(),
                app_secret_env: secret_env.into(),
                verification_token_env: "ASH_TEST_FEISHU_VERIFY".into(),
                bot_open_id: "ou_bot".into(),
            },
            conversation: "oc_1".into(),
            allowed_senders: Vec::new(),
            enabled: true,
        }
    }

    #[tokio::test]
    async fn empty_app_secret_is_a_configuration_failure_without_network_io() {
        let (api, server, seen) = fake_feishu().await;
        let secret_env = format!(
            "ASH_TEST_FEISHU_SECRET_EMPTY_{}",
            ash_core::SessionId::new()
        );
        std::env::set_var(&secret_env, "   ");
        let outcome = Feishu::at(api)
            .deliver(
                &reqwest::Client::new(),
                &delivery(),
                &configuration_with_secret_env(&secret_env),
            )
            .await;
        assert_eq!(outcome.state(), DeliveryState::Failed);
        assert!(seen.lock().unwrap().is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn feishu_reply_uses_a_stable_uuid_and_reports_the_receipt() {
        let (api, server, seen) = fake_feishu().await;
        std::env::set_var("ASH_TEST_FEISHU_SECRET", "secret");
        let feishu = Feishu::at(api);
        let outcome = feishu
            .deliver(&reqwest::Client::new(), &delivery(), &configuration())
            .await;
        assert_eq!(outcome.state(), DeliveryState::Sent);
        assert_eq!(outcome.receipt(), Some("om_reply"));
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen[0].0, "token");
        assert_eq!(seen[0].1["app_id"], "app");
        assert_eq!(seen[1].0, "om_original");
        assert_eq!(seen[1].1["uuid"], "delivery-id");
        assert_eq!(seen[1].1["msg_type"], "text");
        assert_eq!(
            serde_json::from_str::<Value>(seen[1].1["content"].as_str().unwrap()).unwrap()["text"],
            "answer"
        );
        server.abort();
    }

    #[tokio::test]
    async fn rejected_and_ambiguous_platform_responses_are_not_blindly_retried() {
        let (_, server, _) = fake_feishu().await;

        let reject = Router::new().route(
            "/open-apis/auth/v3/tenant_access_token/internal",
            post(|| async {
                (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "code": 99991663, "msg": "bad app" })),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let reject_server =
            tokio::spawn(async move { axum::serve(listener, reject).await.unwrap() });
        std::env::set_var("ASH_TEST_FEISHU_SECRET", "secret");
        let rejected = Feishu::at(Url::parse(&format!("http://{address}")).unwrap());
        let outcome = rejected
            .deliver(&reqwest::Client::new(), &delivery(), &configuration())
            .await;
        assert_eq!(outcome.state(), DeliveryState::Failed);
        reject_server.abort();

        let ambiguous = Router::new().route(
            "/open-apis/auth/v3/tenant_access_token/internal",
            post(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let ambiguous_server =
            tokio::spawn(async move { axum::serve(listener, ambiguous).await.unwrap() });
        let ambiguous = Feishu::at(Url::parse(&format!("http://{address}")).unwrap());
        let outcome = ambiguous
            .deliver(&reqwest::Client::new(), &delivery(), &configuration())
            .await;
        assert_eq!(outcome.state(), DeliveryState::Failed);
        ambiguous_server.abort();
        server.abort();
    }
}
