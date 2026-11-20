//! Native channel ingress and outbound delivery.
//!
//! Platform ingress connects out from the host. Each reply attempt is explicit;
//! Feishu's `uuid` deduplicates only within the platform's limited window.
use crate::{feishu_ws, qq, weixin, WebState};
#[cfg(test)]
use ash_app::DeliveryState;
use ash_app::{
    App, BotAutoAccount, ChannelConfiguration, ChannelDelivery, ChannelInput, ChannelReceipt,
    ChannelTransport, DeliveryOutcome,
};
use ash_core::{AppError, AshError, CancellationToken, Input, SessionId};
use reqwest::Url;
use secrecy::{ExposeSecret, SecretString};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, time::Duration};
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
        credential: &SecretString,
    ) -> DeliveryOutcome {
        let ChannelTransport::Feishu { app_id } = &configuration.transport else {
            return failed("channel is not a Feishu channel");
        };
        let token = match self
            .tenant_token(client, app_id, credential.expose_secret())
            .await
        {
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
            Some(payload) => Err(failed(format!("获取飞书访问令牌失败（{}）", payload.code))),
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
            Some(payload) => failed(format!("飞书拒绝回复（{}）", payload.code)),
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
    tenant_access_token: Option<String>,
}

#[derive(Deserialize)]
struct ReplyResponse {
    #[serde(default)]
    code: i64,
    #[serde(default)]
    data: Option<ReplyData>,
}

#[derive(Deserialize)]
struct ReplyData {
    #[serde(default)]
    message_id: Option<String>,
}

fn failed(error: impl Into<String>) -> DeliveryOutcome {
    DeliveryOutcome::failed(error)
}

fn unknown(error: impl Into<String>) -> DeliveryOutcome {
    DeliveryOutcome::unknown(error)
}

fn classify_token(status: reqwest::StatusCode, payload: Option<&TokenResponse>) -> DeliveryOutcome {
    let detail = payload.map(|payload| format!("获取飞书访问令牌失败（{}）", payload.code));
    // No reply was attempted, so every token failure is safely retryable.
    failed(detail.unwrap_or_else(|| format!("飞书拒绝访问令牌请求（HTTP {status}）")))
}

fn classify_reply(status: reqwest::StatusCode, payload: Option<&ReplyResponse>) -> DeliveryOutcome {
    let detail = payload.map(|payload| format!("飞书拒绝回复（{}）", payload.code));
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
                    outcome = deliver(&state, &client, &feishu, &delivery, &configuration) => outcome,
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
    state: &WebState,
    client: &reqwest::Client,
    feishu: &Feishu,
    delivery: &ChannelDelivery,
    configuration: &ChannelConfiguration,
) -> DeliveryOutcome {
    let Some(account) = configuration.transport.account_id() else {
        return failed("非原生渠道不支持投递");
    };
    let credential = match state.app.channel_credential(account).await {
        Ok(Some(credential)) => credential,
        Ok(None) => return failed("渠道凭据未配置"),
        Err(_) => return failed("无法读取渠道凭据"),
    };
    tokio::time::timeout(DELIVERY_DEADLINE, async {
        match &configuration.transport {
            ChannelTransport::Local => failed("非原生渠道不支持投递"),
            ChannelTransport::Feishu { .. } => {
                feishu
                    .deliver(client, delivery, configuration, &credential)
                    .await
            }
            ChannelTransport::Qq { .. } => {
                qq::deliver(client, delivery, configuration, &credential).await
            }
            ChannelTransport::Weixin { .. } => {
                weixin::deliver(client, delivery, configuration, &credential).await
            }
        }
    })
    .await
    .unwrap_or_else(|_| unknown("投递超时，发送结果未知"))
}

struct Inbound {
    owner: SessionId,
    credential_version: String,
    cancellation: CancellationToken,
    task: JoinHandle<()>,
}

impl Inbound {
    fn matches(&self, account: &BotAutoAccount, credential_version: &str) -> bool {
        !self.task.is_finished()
            && self.credential_version == credential_version
            && self.owner == account.bot_id
    }
}

pub(super) struct Ingress {
    account: BotAutoAccount,
    credential_version: String,
}

impl Ingress {
    pub(super) fn new(account: BotAutoAccount, credential_version: String) -> Self {
        Self {
            account,
            credential_version,
        }
    }

    pub(super) fn transport(&self) -> &ChannelTransport {
        &self.account.transport
    }

    pub(super) async fn receive(
        &self,
        app: &App,
        input: ChannelInput,
        display_name: Option<&str>,
    ) -> Result<Option<ChannelReceipt>, AshError> {
        if !self
            .transport()
            .is_private_conversation(&input.conversation, &input.sender)
        {
            return Ok(None);
        }
        let name = conversation_name(display_name, &input.sender);
        app.receive_from_account(
            self.account.clone(),
            Some(self.credential_version.clone()),
            input,
            name,
        )
        .await
    }
}

fn conversation_name(display_name: Option<&str>, sender: &str) -> String {
    // Match the App's 256-byte channel name limit without splitting UTF-8.
    const LIMIT: usize = 256;
    for candidate in display_name.into_iter().chain([sender]) {
        let mut name = String::new();
        let mut space = false;
        for ch in candidate.chars() {
            if ch.is_whitespace() {
                space = !name.is_empty();
                continue;
            }
            // Removing directional controls keeps one label from reordering adjacent UI text.
            if ch.is_control()
                || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                continue;
            }
            if name.len() + usize::from(space) + ch.len_utf8() > LIMIT {
                break;
            }
            if space {
                name.push(' ');
                space = false;
            }
            name.push(ch);
        }
        if !name.is_empty() {
            return name;
        }
    }
    "私聊".into()
}

/// Only persisted native accounts own platform connections.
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
            _ = state.inbound.notified() => {},
            _ = poll.tick() => {},
        }
        let Ok(accounts) = state.app.bot_auto_accounts().await else {
            continue;
        };
        let Ok(versions) = state.app.channel_credential_versions().await else {
            tracing::warn!("cannot read channel credential versions");
            continue;
        };
        let accounts: BTreeMap<_, _> = accounts
            .into_iter()
            .filter_map(|account| {
                let id = account.transport.account_id()?;
                let version = versions.get(&id)?;
                Some((id, (account, version)))
            })
            .collect();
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
        for (id, (account, version)) in accounts {
            if workers
                .get(&id)
                .is_some_and(|worker| worker.matches(&account, version))
            {
                continue;
            }
            if let Some(worker) = workers.remove(&id) {
                stop(worker).await;
            }
            let credential = tokio::select! {
                _ = state.shutdown.cancelled() => break,
                result = inbound_credential(&state.app, &id, version) => result,
            };
            let credential = match credential {
                Ok(Some(credential)) => credential,
                Ok(None) => continue,
                Err(_) => {
                    tracing::warn!(account = %id, "cannot read channel credential");
                    continue;
                }
            };
            let cancellation = CancellationToken::new();
            let owner = account.bot_id;
            let ingress = Ingress::new(account, version.clone());
            let task = spawn_receive(&state, ingress, cancellation.clone(), credential);
            workers.insert(
                id,
                Inbound {
                    owner,
                    credential_version: version.clone(),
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

/// A rotation between the lookup and version read invalidates the pairing.
async fn inbound_credential(
    app: &App,
    account: &str,
    version: &str,
) -> Result<Option<SecretString>, AshError> {
    let credential = app.channel_credential(account.to_owned()).await?;
    if credential.is_some()
        && app
            .channel_credential_versions()
            .await?
            .get(account)
            .map(String::as_str)
            == Some(version)
    {
        Ok(credential)
    } else {
        Ok(None)
    }
}

fn spawn_receive(
    state: &WebState,
    ingress: Ingress,
    cancellation: CancellationToken,
    credential: SecretString,
) -> JoinHandle<()> {
    match ingress.transport() {
        ChannelTransport::Feishu { .. } => tokio::spawn(receive_feishu(
            state.clone(),
            ingress,
            cancellation,
            credential,
        )),
        ChannelTransport::Qq { .. } => tokio::spawn(qq::receive(
            state.app.clone(),
            ingress,
            cancellation,
            credential,
        )),
        ChannelTransport::Weixin { .. } => tokio::spawn(weixin::receive(
            state.app.clone(),
            ingress,
            cancellation,
            credential,
        )),
        ChannelTransport::Local => unreachable!("only platform accounts own ingress workers"),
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
        let _ = task.await;
    }
}

async fn receive_feishu(
    state: WebState,
    ingress: Ingress,
    stop: CancellationToken,
    credential: SecretString,
) {
    let ChannelTransport::Feishu { app_id } = ingress.transport() else {
        return;
    };
    let client = match production_client() {
        Ok(client) => client,
        Err(_) => {
            tracing::error!(%app_id, "无法创建飞书 HTTP 客户端");
            stop.cancelled().await;
            return;
        }
    };
    reconnect_feishu(&stop, app_id, || {
        feishu_ws::listen(&client, app_id, credential.expose_secret(), |envelope| {
            ingest_feishu_authenticated(&state, &ingress, envelope)
        })
    })
    .await;
}

async fn reconnect_feishu<F, Fut>(stop: &CancellationToken, app_id: &str, mut connect: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    let mut delay = Duration::from_secs(1);
    loop {
        let started = tokio::time::Instant::now();
        tokio::select! {
            _ = stop.cancelled() => return,
            result = connect() => {
                if let Err(error) = result {
                    tracing::warn!(%app_id, %error, "飞书长连接断开，等待重连");
                }
            }
        }
        if started.elapsed() >= Duration::from_secs(60) {
            delay = Duration::from_secs(1);
        }
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = tokio::time::sleep(delay) => {},
        }
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

pub(super) async fn ingest_feishu_authenticated(
    state: &WebState,
    ingress: &Ingress,
    envelope: Value,
) -> bool {
    if envelope
        .pointer("/header/event_type")
        .and_then(Value::as_str)
        != Some("im.message.receive_v1")
    {
        return true;
    }
    let Some(input) = envelope.get("event").and_then(message_input) else {
        return true;
    };
    match ingress.receive(&state.app, input, None).await {
        Ok(receipt) => {
            if receipt.is_some() {
                state.outbox.notify_one();
            }
            true
        }
        Err(AshError::App(
            AppError::Forbidden
            | AppError::NotFound
            | AppError::Busy
            | AppError::Conflict
            | AppError::PayloadTooLarge
            | AppError::ItemTooLarge { .. },
        )) => true,
        Err(error) => {
            tracing::warn!(%error, "飞书入站未确认入库");
            false
        }
    }
}

/// Translate private messages from a verified Feishu account. `chat_id` is
/// deliberately not an identity; the sender's app-scoped OpenID owns the session.
fn message_input(event: &Value) -> Option<ChannelInput> {
    if event.pointer("/sender/sender_type").and_then(Value::as_str) != Some("user") {
        return None;
    }
    let message = event.get("message")?;
    if message.get("chat_type").and_then(Value::as_str) != Some("p2p")
        || message.get("message_type").and_then(Value::as_str) != Some("text")
    {
        return None;
    }
    let sender = event
        .pointer("/sender/sender_id/open_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())?
        .to_owned();
    let external_id = message
        .get("message_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())?
        .to_owned();
    let content = message.get("content").and_then(Value::as_str)?;
    let text = serde_json::from_str::<TextContent>(content).ok()?.text;
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    Some(ChannelInput {
        external_id,
        conversation: format!("p2p:{sender}"),
        sender,
        reply_context: None,
        input: Input::user(text),
    })
}

#[derive(Deserialize)]
struct TextContent {
    text: String,
}

#[cfg(test)]
pub(super) async fn save_test_account(
    app: &App,
    bot_id: ash_core::SessionId,
    transport: ChannelTransport,
    secret: &str,
) -> (BotAutoAccount, String) {
    let account = app
        .save_bot_auto_account(
            BotAutoAccount { bot_id, transport },
            Some(SecretString::from(secret)),
        )
        .await
        .unwrap();
    let version = app
        .channel_credential_versions()
        .await
        .unwrap()
        .remove(&account.transport.account_id().unwrap())
        .unwrap();
    (account, version)
}

#[cfg(test)]
#[path = "channel_regressions.rs"]
mod regressions;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::Path,
        http::StatusCode,
        routing::{get, post},
        Json, Router,
    };
    use std::sync::{Arc, Mutex};

    fn event(value: Value) -> Option<ChannelInput> {
        message_input(&value)
    }

    fn text_event(chat_type: &str, text: &str, mentions: Value) -> Value {
        json!({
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
    async fn only_live_workers_with_the_same_owner_and_credential_are_reused() {
        let account = BotAutoAccount {
            bot_id: SessionId::new(),
            transport: configuration().transport,
        };
        let cancellation = CancellationToken::new();
        let stop_signal = cancellation.clone();
        let worker = Inbound {
            owner: account.bot_id,
            credential_version: "version-1".into(),
            cancellation,
            task: tokio::spawn(async move { stop_signal.cancelled().await }),
        };
        assert!(worker.matches(&account, "version-1"));
        assert!(!worker.matches(&account, "version-2"));
        assert!(!worker.matches(
            &BotAutoAccount {
                bot_id: SessionId::new(),
                ..account
            },
            "version-1"
        ));
        stop(worker).await;
    }

    #[test]
    fn incoming_conversation_names_are_sanitized_with_a_sender_fallback() {
        assert_eq!(
            conversation_name(Some("  郑\n\t三\u{202e}\0  "), "openid"),
            "郑 三"
        );
        assert_eq!(conversation_name(Some(" \u{202e} "), "openid"), "openid");
        assert_eq!(conversation_name(None, "openid"), "openid");
        let wide_name = "私".repeat(100);
        assert_eq!(
            conversation_name(Some(&wide_name), "openid"),
            "私".repeat(85)
        );
    }

    #[test]
    fn group_messages_are_ignored_even_with_a_bot_mention() {
        let group = text_event(
            "group",
            "@_user_1 inspect this",
            json!([
                { "key": "@_user_1", "id": { "open_id": "ou_bot" } }
            ]),
        );
        assert!(event(group).is_none());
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

    #[tokio::test]
    async fn feishu_reconnects_after_gateway_close_and_retries_until_cancelled() {
        let stop = CancellationToken::new();
        let mut attempts = 0;
        tokio::time::timeout(
            Duration::from_secs(6),
            reconnect_feishu(&stop, "app", || {
                attempts += 1;
                if attempts == 3 {
                    stop.cancel();
                }
                std::future::ready(if attempts == 2 {
                    Err(anyhow::anyhow!("gateway unavailable"))
                } else {
                    Ok(())
                })
            }),
        )
        .await
        .unwrap();
        assert_eq!(attempts, 3);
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
                "/open-apis/bot/v3/info",
                get(|headers: axum::http::HeaderMap| async move {
                    if headers.get("authorization").and_then(|value| value.to_str().ok()) != Some("Bearer tenant") {
                        return (StatusCode::UNAUTHORIZED, Json(json!({ "code": 1 })));
                    }
                    (StatusCode::OK, Json(json!({ "code": 0, "bot": { "open_id": "ou_bot" } })))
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
            input_id: ash_core::ItemId::new(),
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
        ChannelConfiguration {
            id: "channel".into(),
            name: "Feishu".into(),
            bot_id: ash_core::SessionId::new(),
            transport: ChannelTransport::Feishu {
                app_id: "app".into(),
            },
            conversation: "oc_1".into(),
            enabled: true,
        }
    }

    async fn feishu_fixture(directory: &std::path::Path) -> (Arc<App>, ChannelConfiguration) {
        let models = ash_app::Models::from_config(
            serde_json::from_value(json!({
                "providers": { "test": {
                    "api_key": "unused",
                    "models": { "model": { "protocol": "openai", "context_window": 200000 } }
                } }
            }))
            .unwrap(),
        )
        .unwrap();
        let app = Arc::new(
            ash_app::App::open(
                ash_app::AppConfig {
                    data_dir: directory.join("data"),
                    ..Default::default()
                },
                Arc::new(models),
            )
            .await
            .unwrap(),
        );
        let config = configuration();
        app.create_bot(ash_app::CreateBot {
            id: config.bot_id,
            config: ash_app::BotConfiguration {
                name: "Feishu fixture".into(),
                profile: ash_app::BotProfile::builtin().unwrap(),
                allowed_projects: vec![],
                model: None,
                enabled: false,
            },
        })
        .await
        .unwrap();
        (app, config)
    }

    #[tokio::test]
    async fn ingress_accepts_open_private_text_only_for_the_current_credential() {
        let dir = tempfile::tempdir().unwrap();
        let (app, config) = feishu_fixture(dir.path()).await;
        let (account, previous_version) =
            save_test_account(&app, config.bot_id, config.transport.clone(), "old-secret").await;
        let (_, current_version) =
            save_test_account(&app, config.bot_id, config.transport, "new-secret").await;
        assert_ne!(previous_version, current_version);
        let stale = Ingress::new(account.clone(), previous_version);
        let current = Ingress::new(account, current_version);
        let input = event(text_event("p2p", "hello", Value::Null)).unwrap();
        assert!(stale
            .receive(&app, input.clone(), None)
            .await
            .unwrap()
            .is_none());
        let mut group = input.clone();
        group.conversation = "oc_group".into();
        assert!(current.receive(&app, group, None).await.unwrap().is_none());
        assert!(app.channels().await.unwrap().is_empty());
        assert!(
            current
                .receive(&app, input, None)
                .await
                .unwrap()
                .unwrap()
                .fresh
        );
        let channels = app.channels().await.unwrap();
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].conversation, "p2p:ou_sender");
        assert_eq!(channels[0].name, "ou_sender");
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn feishu_reply_uses_a_stable_uuid_and_reports_the_receipt() {
        let (api, server, seen) = fake_feishu().await;
        let dir = tempfile::tempdir().unwrap();
        let (app, config) = feishu_fixture(dir.path()).await;
        save_test_account(
            &app,
            config.bot_id,
            config.transport.clone(),
            "saved-secret",
        )
        .await;
        let state = WebState::new(app, CancellationToken::new());
        let outcome = deliver(
            &state,
            &reqwest::Client::new(),
            &Feishu::at(api),
            &delivery(),
            &config,
        )
        .await;
        assert_eq!(outcome.state(), DeliveryState::Sent);
        assert_eq!(outcome.receipt(), Some("om_reply"));
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen[0].0, "token");
        assert_eq!(seen[0].1["app_id"], "app");
        assert_eq!(seen[0].1["app_secret"], "saved-secret");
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
                    Json(json!({ "code": 99991663, "msg": "echo of the-credential" })),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let reject_server =
            tokio::spawn(async move { axum::serve(listener, reject).await.unwrap() });
        let rejected = Feishu::at(Url::parse(&format!("http://{address}")).unwrap());
        let outcome = rejected
            .deliver(
                &reqwest::Client::new(),
                &delivery(),
                &configuration(),
                &SecretString::from("the-credential"),
            )
            .await;
        assert_eq!(outcome.state(), DeliveryState::Failed);
        assert_eq!(outcome.error(), Some("获取飞书访问令牌失败（99991663）"));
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
            .deliver(
                &reqwest::Client::new(),
                &delivery(),
                &configuration(),
                &SecretString::from("the-credential"),
            )
            .await;
        assert_eq!(outcome.state(), DeliveryState::Failed);
        ambiguous_server.abort();
        server.abort();
    }
}
