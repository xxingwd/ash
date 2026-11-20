//! The browser receives only the QR contents; iLink confirmation and credential storage stay on the host.
use crate::{bots, channels, weixin, ApiError, WebState};
use ash_app::{BotAutoAccount, ChannelTransport};
use ash_core::{AppError, AshError, SessionId};
use axum::{
    extract::{Path, State},
    http::{header, HeaderName, StatusCode},
    Json,
};
use reqwest::{Client, RequestBuilder, Url};
use secrecy::{ExposeSecret, SecretString};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{sleep, sleep_until, Instant};
use tokio_util::sync::CancellationToken;
use tracing::instrument::WithSubscriber;

const LIFETIME: Duration = Duration::from_secs(5 * 60);
const ISSUE_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_TIMEOUT: Duration = Duration::from_secs(35);
const POLL_INTERVAL: Duration = Duration::from_secs(2);
const MAX_FLOWS: usize = 32;
const NO_STORE: [(HeaderName, &str); 1] = [(header::CACHE_CONTROL, "no-store")];

#[derive(Default)]
pub(super) struct Flows {
    owners: Mutex<BTreeMap<SessionId, Arc<Flow>>>,
}

struct Flow {
    id: SessionId,
    owner: SessionId,
    until: Instant,
    stop: CancellationToken,
    state: Mutex<Phase>,
}

#[derive(Default)]
enum Phase {
    #[default]
    Waiting,
    Scanned,
    Saving,
    Expired,
    Confirmed(AccountView),
    Failed(Failure),
}

impl Phase {
    fn active(&self) -> bool {
        matches!(self, Self::Waiting | Self::Scanned | Self::Saving)
    }
}

impl Flow {
    fn phase(&self) -> std::sync::MutexGuard<'_, Phase> {
        let mut phase = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if Instant::now() >= self.until && matches!(*phase, Phase::Waiting | Phase::Scanned) {
            *phase = Phase::Expired;
        }
        phase
    }

    // Cancellation wins until the persistence handoff. Never report a successful
    // cancellation if the App may already have accepted the credential write.
    fn begin_save(&self) -> bool {
        let mut phase = self.phase();
        if self.stop.is_cancelled() || !matches!(*phase, Phase::Waiting | Phase::Scanned) {
            return false;
        }
        *phase = Phase::Saving;
        true
    }
}

impl Flows {
    fn owners(&self) -> std::sync::MutexGuard<'_, BTreeMap<SessionId, Arc<Flow>>> {
        let mut owners = self
            .owners
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let now = Instant::now();
        owners.retain(|_, flow| {
            !flow.stop.is_cancelled()
                && (now < flow.until + LIFETIME || matches!(*flow.phase(), Phase::Saving))
        });
        owners
    }

    fn reserve(
        &self,
        owner: SessionId,
        shutdown: &CancellationToken,
    ) -> Result<Arc<Flow>, ApiError> {
        let mut owners = self.owners();
        if let Some(old) = owners.get(&owner) {
            if old.phase().active() {
                return Err(ApiError::Conflict("该 Bot 已在等待微信扫码".into()));
            }
        } else if owners.len() >= MAX_FLOWS {
            return Err(ApiError::Unavailable("微信扫码连接过多，请稍后重试".into()));
        }
        let flow = Arc::new(Flow {
            id: SessionId::new(),
            owner,
            until: Instant::now() + LIFETIME,
            stop: shutdown.child_token(),
            state: Mutex::default(),
        });
        owners.insert(owner, flow.clone());
        Ok(flow)
    }

    fn status(&self, owner: SessionId, id: SessionId) -> Result<LoginStatus, ApiError> {
        let owners = self.owners();
        let flow = owners
            .get(&owner)
            .filter(|flow| flow.id == id)
            .ok_or_else(missing)?;
        let result = match &*flow.phase() {
            Phase::Waiting => Ok(LoginStatus::Waiting),
            Phase::Scanned | Phase::Saving => Ok(LoginStatus::Scanned),
            Phase::Expired => Ok(LoginStatus::Expired),
            Phase::Confirmed(account) => Ok(LoginStatus::Confirmed {
                account: account.clone(),
            }),
            Phase::Failed(failure) => Err(failure.into_api()),
        };
        result
    }

    fn cancel(&self, owner: SessionId, id: SessionId) -> Result<(), ApiError> {
        let mut owners = self.owners();
        let Some(flow) = owners.get(&owner).filter(|flow| flow.id == id) else {
            return Ok(());
        };
        {
            let phase = flow.phase();
            if matches!(*phase, Phase::Saving) {
                return Err(ApiError::Conflict("微信登录已确认，正在保存账号".into()));
            }
            flow.stop.cancel();
        }
        owners.remove(&owner);
        Ok(())
    }
}

fn missing() -> ApiError {
    ApiError::NotFound("微信扫码会话不存在".into())
}

#[derive(Clone, Serialize)]
pub(super) struct AccountView {
    transport: WeixinView,
    credential_saved: bool,
}

#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WeixinView {
    Weixin { bot_id: String },
}

impl AccountView {
    fn from_saved(account: BotAutoAccount) -> Option<Self> {
        let ChannelTransport::Weixin { bot_id } = account.transport else {
            return None;
        };
        Some(Self {
            transport: WeixinView::Weixin { bot_id },
            credential_saved: true,
        })
    }
}

#[derive(Serialize)]
pub(super) struct Started {
    id: SessionId,
    qr_url: String,
    expires_in: u64,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum LoginStatus {
    Waiting,
    Scanned,
    Expired,
    Confirmed { account: AccountView },
}

#[derive(Clone, Copy)]
enum Failure {
    InvalidConfirmation,
    VerificationRequired,
    OwnershipConflict,
    RemovedBot,
    SaveFailed,
}

impl Failure {
    fn into_api(self) -> ApiError {
        match self {
            Self::InvalidConfirmation => ApiError::Unavailable("微信登录确认响应无效".into()),
            Self::VerificationRequired => {
                ApiError::Conflict("微信要求额外验证，请在微信端完成后重试".into())
            }
            Self::OwnershipConflict => {
                ApiError::Conflict("无法绑定此微信账号，请检查账号归属和 Bot 状态".into())
            }
            Self::RemovedBot => ApiError::NotFound("Bot 不存在".into()),
            Self::SaveFailed => ApiError::Unavailable("无法保存微信账号，请重试".into()),
        }
    }
}

#[derive(Deserialize)]
struct Issued {
    qrcode: SecretString,
    qrcode_img_content: String,
}

#[derive(Deserialize)]
#[serde(tag = "status")]
enum RemoteStatus {
    #[serde(rename = "wait")]
    Waiting,
    #[serde(rename = "scaned", alias = "scaned_but_redirect")]
    Scanned,
    #[serde(rename = "expired")]
    Expired,
    #[serde(rename = "confirmed")]
    Confirmed {
        ilink_bot_id: Option<String>,
        bot_token: Option<SecretString>,
    },
    #[serde(
        rename = "need_verifycode",
        alias = "confirmed_but_need_verifycode",
        alias = "verify_code_blocked",
        alias = "binded_redirect"
    )]
    VerificationRequired,
    #[serde(other)]
    Unknown,
}

struct Ilink {
    base: Url,
    http: Client,
}

impl Ilink {
    fn request(
        &self,
        method: reqwest::Method,
        endpoint: &str,
        query: (&str, &str),
        timeout: Duration,
    ) -> RequestBuilder {
        let mut url = self.base.clone();
        url.set_path(endpoint);
        url.query_pairs_mut().append_pair(query.0, query.1);
        self.http
            .request(method, url)
            .timeout(timeout)
            .header("iLink-App-Id", "bot")
            .header("iLink-App-ClientVersion", weixin::client_version())
    }

    async fn issue(&self) -> Result<Issued, ApiError> {
        let response = self
            .request(
                reqwest::Method::POST,
                "/ilink/bot/get_bot_qrcode",
                ("bot_type", "3"),
                ISSUE_TIMEOUT,
            )
            .header("AuthorizationType", "ilink_bot_token")
            .header("X-WECHAT-UIN", weixin::wechat_uin())
            .json(&serde_json::json!({"local_token_list": []}))
            .send()
            .await
            .map_err(|_| unavailable())?;
        let issued: Issued = decode(response).await.map_err(|_| unavailable())?;
        if !valid_opaque(issued.qrcode.expose_secret(), 4096)
            || !valid_qr_url(&issued.qrcode_img_content)
        {
            return Err(unavailable());
        }
        Ok(issued)
    }

    async fn status(&self, qrcode: &SecretString) -> Result<RemoteStatus, ()> {
        let response = self
            .request(
                reqwest::Method::GET,
                "/ilink/bot/get_qrcode_status",
                ("qrcode", qrcode.expose_secret()),
                POLL_TIMEOUT,
            )
            .send()
            .await
            .map_err(|_| ())?;
        decode(response).await
    }
}

async fn decode<T: DeserializeOwned>(response: reqwest::Response) -> Result<T, ()> {
    if !response.status().is_success() {
        return Err(());
    }
    channels::response_json(response).await.map_err(|_| ())
}

fn valid_opaque(value: &str, limit: usize) -> bool {
    !value.is_empty()
        && value.len() <= limit
        && !value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
}

fn valid_qr_url(value: &str) -> bool {
    valid_opaque(value, 2048)
        && Url::parse(value).is_ok_and(|url| {
            url.scheme() == "https"
                && matches!(
                    url.host_str(),
                    Some("ilinkai.weixin.qq.com" | "liteapp.weixin.qq.com" | "weixin.qq.com")
                )
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
        })
}

fn unavailable() -> ApiError {
    ApiError::Unavailable("无法获取微信登录二维码，请稍后重试".into())
}

pub(super) async fn start(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<([(HeaderName, &'static str); 1], Json<Started>), ApiError> {
    let owner = bots::session_id(&id)?;
    let ilink = Ilink {
        base: weixin::api_url(),
        http: channels::production_client().map_err(|_| unavailable())?,
    };
    start_flow(state, owner, ilink, POLL_INTERVAL)
        .await
        .map(|started| (NO_STORE, Json(started)))
}

async fn start_flow(
    state: WebState,
    owner: SessionId,
    ilink: Ilink,
    interval: Duration,
) -> Result<Started, ApiError> {
    state.app.bot(owner).await?;
    let flow = state.weixin_login.reserve(owner, &state.shutdown)?;
    let guard = flow.stop.clone().drop_guard();
    // Never attach iLink's sensitive query strings or response bodies to traces.
    let issued = tokio::select! {
        biased;
        _ = flow.stop.cancelled() => return Err(missing()),
        result = ilink.issue().with_subscriber(tracing::Dispatch::none()) => result?,
    };
    let started = Started {
        id: flow.id,
        qr_url: issued.qrcode_img_content,
        expires_in: flow
            .until
            .saturating_duration_since(Instant::now())
            .as_secs(),
    };
    guard.disarm();
    tokio::spawn(run_flow(state, flow, ilink, issued.qrcode, interval));
    Ok(started)
}

pub(super) async fn poll(
    State(state): State<WebState>,
    Path((id, flow)): Path<(String, SessionId)>,
) -> Result<([(HeaderName, &'static str); 1], Json<LoginStatus>), ApiError> {
    state
        .weixin_login
        .status(bots::session_id(&id)?, flow)
        .map(|status| (NO_STORE, Json(status)))
}

pub(super) async fn cancel(
    State(state): State<WebState>,
    Path((id, flow)): Path<(String, SessionId)>,
) -> Result<StatusCode, ApiError> {
    state.weixin_login.cancel(bots::session_id(&id)?, flow)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn run_flow(
    state: WebState,
    flow: Arc<Flow>,
    ilink: Ilink,
    qrcode: SecretString,
    interval: Duration,
) {
    // iLink does the long-polling. Browser requests read a snapshot and cannot
    // create extra upstream requests or repeat the credential write.
    let mut delay = Duration::ZERO;
    loop {
        let result = tokio::select! {
            biased;
            _ = flow.stop.cancelled() => return,
            _ = sleep_until(flow.until) => {
                *flow.phase() = Phase::Expired;
                return;
            }
            result = async {
                sleep(delay).await;
                ilink.status(&qrcode).await
            }.with_subscriber(tracing::Dispatch::none()) => result,
        };
        delay = interval;
        match result {
            Ok(RemoteStatus::Scanned) => {
                let mut phase = flow.phase();
                if matches!(*phase, Phase::Waiting) {
                    *phase = Phase::Scanned;
                }
            }
            Ok(RemoteStatus::Expired) => {
                *flow.phase() = Phase::Expired;
                return;
            }
            Ok(RemoteStatus::VerificationRequired) => {
                *flow.phase() = Phase::Failed(Failure::VerificationRequired);
                return;
            }
            Ok(RemoteStatus::Confirmed {
                ilink_bot_id,
                bot_token,
            }) => {
                let (Some(id), Some(token)) = (ilink_bot_id, bot_token) else {
                    *flow.phase() = Phase::Failed(Failure::InvalidConfirmation);
                    return;
                };
                if !valid_opaque(&id, 256) || !valid_opaque(token.expose_secret(), 4096) {
                    *flow.phase() = Phase::Failed(Failure::InvalidConfirmation);
                    return;
                }
                if !flow.begin_save() {
                    return;
                }
                let result = match state.app.save_weixin_login(flow.owner, id, token).await {
                    Ok(account) => {
                        state.inbound.notify_one();
                        AccountView::from_saved(account)
                            .map_or(Phase::Failed(Failure::SaveFailed), Phase::Confirmed)
                    }
                    Err(AshError::App(
                        AppError::Conflict | AppError::Busy | AppError::Forbidden,
                    )) => Phase::Failed(Failure::OwnershipConflict),
                    Err(AshError::App(AppError::NotFound)) => Phase::Failed(Failure::RemovedBot),
                    Err(_) => Phase::Failed(Failure::SaveFailed),
                };
                *flow.phase() = result;
                return;
            }
            Ok(RemoteStatus::Waiting | RemoteStatus::Unknown) | Err(()) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_app::{App, AppConfig, BotConfiguration, CreateBot, Models};
    use axum::{
        extract::Query,
        http::HeaderMap,
        response::IntoResponse,
        routing::{get, post},
        Router,
    };
    use serde_json::{json, Value};
    use tokio::{net::TcpListener, sync::mpsc, task::JoinHandle};

    const QR: &str = "https://liteapp.weixin.qq.com/qr/fixture";
    const TICKET: &str = "remote+ticket/?&";
    const TOKEN: &str = "fixture-bot-token";
    const BOT_ID: &str = "fixture@im.bot";

    async fn fixture_bot(state: &WebState) -> SessionId {
        let id = SessionId::new();
        state
            .app
            .create_bot(CreateBot {
                id,
                config: BotConfiguration {
                    name: "QR fixture".into(),
                    model: None,
                    profile: ash_app::BotProfile::builtin().unwrap(),
                    allowed_projects: vec![],
                    enabled: false,
                },
            })
            .await
            .unwrap();
        id
    }

    async fn fixture() -> (tempfile::TempDir, WebState, SessionId) {
        let dir = tempfile::tempdir().unwrap();
        let models = Models::from_config(serde_json::from_value(json!({
            "providers": { "test": { "api_key": "unused", "models": { "model": { "protocol": "openai" } } } }
        })).unwrap()).unwrap();
        let app = App::open(
            AppConfig {
                data_dir: dir.path().join("data"),
                ..Default::default()
            },
            Arc::new(models),
        )
        .await
        .unwrap();
        let state = WebState::new(Arc::new(app), CancellationToken::new());
        let owner = fixture_bot(&state).await;
        (dir, state, owner)
    }

    async fn mock(router: Router) -> (Ilink, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        (Ilink { base, http }, task)
    }

    async fn fake() -> (
        Ilink,
        mpsc::Sender<Value>,
        mpsc::Receiver<()>,
        JoinHandle<()>,
    ) {
        let (statuses, receiver) = mpsc::channel::<Value>(8);
        let (polls, seen) = mpsc::channel(8);
        let receiver = Arc::new(tokio::sync::Mutex::new(receiver));
        let router = Router::new()
            .route(
                "/ilink/bot/get_bot_qrcode",
                post(
                    |headers: HeaderMap,
                     Query(query): Query<BTreeMap<String, String>>,
                     Json(body): Json<Value>| async move {
                        assert_eq!(query.get("bot_type").map(String::as_str), Some("3"));
                        assert_eq!(headers["ilink-app-id"], "bot");
                        assert!(!headers.contains_key("authorization"));
                        assert_eq!(body, json!({"local_token_list":[]}));
                        Json(json!({"qrcode":TICKET,"qrcode_img_content":QR}))
                    },
                ),
            )
            .route(
                "/ilink/bot/get_qrcode_status",
                get(move |Query(query): Query<BTreeMap<String, String>>| {
                    let receiver = receiver.clone();
                    let polls = polls.clone();
                    async move {
                        assert_eq!(query.get("qrcode").map(String::as_str), Some(TICKET));
                        polls.send(()).await.unwrap();
                        Json(
                            receiver
                                .lock()
                                .await
                                .recv()
                                .await
                                .unwrap_or(json!({"status":"expired"})),
                        )
                    }
                }),
            );
        let (ilink, task) = mock(router).await;
        (ilink, statuses, seen, task)
    }

    async fn until_status(
        state: &WebState,
        owner: SessionId,
        id: SessionId,
        expected: &str,
    ) -> Value {
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                let status = state.weixin_login.status(owner, id).unwrap();
                let value = serde_json::to_value(status).unwrap();
                if value["status"] == expected {
                    return value;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap()
    }

    fn confirmed() -> Value {
        json!({"status":"confirmed","ilink_bot_id": BOT_ID, "bot_token": TOKEN,
            "ilink_user_id":"not-authorized", "baseurl":"http://127.0.0.1:1/not-trusted"})
    }

    #[tokio::test]
    async fn confirmed_login_returns_only_account_metadata_and_saves_credentials() {
        let (_dir, state, owner) = fixture().await;
        let other = fixture_bot(&state).await;
        let (api, statuses, mut polls, server) = fake().await;
        let started = start_flow(state.clone(), owner, api, Duration::from_millis(10))
            .await
            .unwrap();
        assert_eq!(started.qr_url, QR);
        let json = serde_json::to_value(&started).unwrap();
        assert!(json.get("qrcode").is_none());
        assert!(matches!(
            state.weixin_login.status(other, started.id),
            Err(ApiError::NotFound(_))
        ));
        assert_eq!(
            until_status(&state, owner, started.id, "waiting").await,
            json!({"status":"waiting"})
        );
        polls.recv().await.unwrap();
        statuses
            .send(json!({"status":"scaned_but_redirect","redirect_host":"127.0.0.1:1"}))
            .await
            .unwrap();
        assert_eq!(
            until_status(&state, owner, started.id, "scanned").await,
            json!({"status":"scanned"})
        );
        assert!(state.app.bot_auto_accounts().await.unwrap().is_empty());
        polls.recv().await.unwrap();
        statuses.send(confirmed()).await.unwrap();
        let done = until_status(&state, owner, started.id, "confirmed").await;
        assert_eq!(
            done,
            json!({"status":"confirmed", "account":{
                "transport":{"kind":"weixin","bot_id":BOT_ID}, "credential_saved":true
            }})
        );
        assert_eq!(state.app.bot_auto_accounts().await.unwrap().len(), 1);
        assert_eq!(
            state
                .app
                .channel_credential(format!("weixin:{BOT_ID}"))
                .await
                .unwrap()
                .unwrap()
                .expose_secret(),
            TOKEN
        );
        server.abort();
        state.app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn expired_platform_qr_code_does_not_create_an_account() {
        let (_dir, state, owner) = fixture().await;
        let (api, statuses, mut polls, server) = fake().await;
        let started = start_flow(state.clone(), owner, api, Duration::from_millis(10))
            .await
            .unwrap();
        polls.recv().await.unwrap();
        statuses.send(json!({"status":"expired"})).await.unwrap();
        assert_eq!(
            until_status(&state, owner, started.id, "expired").await,
            json!({"status":"expired"})
        );
        assert!(state.app.bot_auto_accounts().await.unwrap().is_empty());
        server.abort();
        state.app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn confirming_again_rotates_the_token_without_changing_the_owner() {
        let (_dir, state, owner) = fixture().await;
        state
            .app
            .save_bot_auto_account(
                BotAutoAccount {
                    bot_id: owner,
                    transport: ChannelTransport::Weixin {
                        bot_id: BOT_ID.into(),
                    },
                },
                Some("prior-token".into()),
            )
            .await
            .unwrap();
        let (api, statuses, mut polls, server) = fake().await;
        let started = start_flow(state.clone(), owner, api, Duration::from_millis(10))
            .await
            .unwrap();
        polls.recv().await.unwrap();
        statuses.send(confirmed()).await.unwrap();
        let done = until_status(&state, owner, started.id, "confirmed").await;
        assert_eq!(done["account"]["transport"]["bot_id"], BOT_ID);
        let accounts = state.app.bot_auto_accounts().await.unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].bot_id, owner);
        assert_eq!(
            state
                .app
                .channel_credential(format!("weixin:{BOT_ID}"))
                .await
                .unwrap()
                .unwrap()
                .expose_secret(),
            TOKEN
        );
        server.abort();
        state.app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn cancelling_an_in_flight_platform_poll_cannot_save_credentials() {
        let (_dir, state, owner) = fixture().await;
        let (api, statuses, mut polls, server) = fake().await;
        let started = start_flow(state.clone(), owner, api, Duration::from_millis(10))
            .await
            .unwrap();
        polls.recv().await.unwrap();
        state.weixin_login.cancel(owner, started.id).unwrap();
        statuses.send(confirmed()).await.unwrap();
        assert!(matches!(
            state.weixin_login.status(owner, started.id),
            Err(ApiError::NotFound(_))
        ));
        assert!(state.app.bot_auto_accounts().await.unwrap().is_empty());
        assert!(state
            .app
            .channel_credential(format!("weixin:{BOT_ID}"))
            .await
            .unwrap()
            .is_none());
        server.abort();
        state.app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn qr_issuance_does_not_follow_redirects_or_use_get() {
        for status in [
            StatusCode::METHOD_NOT_ALLOWED,
            StatusCode::TEMPORARY_REDIRECT,
        ] {
            let (api, server) = mock(
                Router::new().route(
                    "/ilink/bot/get_bot_qrcode",
                    post(move || async move {
                        (status, [(header::LOCATION, "/ilink/bot/get_bot_qrcode")]).into_response()
                    })
                    .get(|| async { Json(json!({"qrcode": TICKET, "qrcode_img_content": QR})) }),
                ),
            )
            .await;
            assert!(api.issue().await.is_err());
            server.abort();
        }
    }

    #[test]
    fn admission_is_bounded_and_cancellation_cannot_win_after_persistence_handoff() {
        let shutdown = CancellationToken::new();
        let flows = Flows::default();
        let owner = SessionId::new();
        let flow = flows.reserve(owner, &shutdown).unwrap();
        assert!(matches!(
            flows.reserve(owner, &shutdown),
            Err(ApiError::Conflict(_))
        ));
        for _ in 1..MAX_FLOWS {
            flows.reserve(SessionId::new(), &shutdown).unwrap();
        }
        assert!(matches!(
            flows.reserve(SessionId::new(), &shutdown),
            Err(ApiError::Unavailable(_))
        ));
        assert!(flow.begin_save());
        assert!(matches!(
            flows.cancel(owner, flow.id),
            Err(ApiError::Conflict(_))
        ));
    }

    #[test]
    fn qr_contents_must_be_a_bounded_official_https_url() {
        assert!(valid_qr_url(QR));
        assert!(valid_qr_url(
            "https://ilinkai.weixin.qq.com/ilink/q/fixture"
        ));
        for url in [
            "https://liteapp.weixin.qq.com.example.org/qr",
            "https://ilinkai.weixin.qq.com.example.org/qr",
            "http://ilinkai.weixin.qq.com/qr",
            "https://evil@ilinkai.weixin.qq.com/qr",
            "https://weixin.qq.com:9876/qr",
        ] {
            assert!(!valid_qr_url(url));
        }
    }
}
