use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

use ash_app::{ExtensionConfiguration, ModelConfiguration, ModelDefinition};
use ash_protocol::Protocol;
use axum::{
    extract::{FromRequestParts, Query},
    http::{request::Parts, StatusCode},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};

use crate::{ApiError, WebState};

/// Register server-owned configuration routes only on an operator-authorized router.
pub(super) fn routes(router: Router<WebState>) -> Router<WebState> {
    router
        .route("/api/settings/models", get(models).put(save_models))
        .route("/api/settings/models/discover", post(discover))
        .route(
            "/api/settings/extensions",
            get(extensions).put(save_extensions),
        )
        .route("/api/settings/skills", get(skills).post(install_skills))
        .route("/api/settings/skills/reload", post(reload_skills))
}

pub(super) struct SettingsHost(Arc<ash_app::App>);

impl FromRequestParts<WebState> for SettingsHost {
    type Rejection = ApiError;

    async fn from_request_parts(_: &mut Parts, state: &WebState) -> Result<Self, ApiError> {
        if !state.app.settings_enabled() {
            return Err(ApiError::Unavailable(
                "settings require a configured flat host".into(),
            ));
        }
        Ok(Self(state.app.clone()))
    }
}

#[derive(Serialize)]
pub(super) struct ProfilesResponse {
    profiles: Vec<ash_agent::Profile>,
}

pub(super) async fn profiles() -> Result<Json<ProfilesResponse>, ApiError> {
    Ok(Json(ProfilesResponse {
        profiles: ash_agent::Profile::builtins()?,
    }))
}

#[derive(Serialize)]
pub(super) struct ProviderResponse {
    base_url: Option<String>,
    has_api_key: bool,
    models: BTreeMap<String, ModelDefinition>,
}

pub(super) async fn models(
    SettingsHost(app): SettingsHost,
) -> Result<Json<BTreeMap<String, ProviderResponse>>, ApiError> {
    let config = app
        .model_configuration()
        .await
        .map_err(ApiError::internal)?;
    let providers = config
        .providers
        .into_iter()
        .map(|(id, provider)| {
            (
                id,
                ProviderResponse {
                    base_url: provider.base_url,
                    has_api_key: provider.api_key.is_some_and(|key| !key.is_empty()),
                    models: provider.models,
                },
            )
        })
        .collect();
    Ok(Json(providers))
}

pub(super) async fn save_models(
    SettingsHost(app): SettingsHost,
    Json(config): Json<ModelConfiguration>,
) -> Result<StatusCode, ApiError> {
    app.save_model_configuration(config).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn extensions(
    SettingsHost(app): SettingsHost,
) -> Result<Json<ExtensionConfiguration>, ApiError> {
    Ok(Json(
        app.extension_configuration()
            .await
            .map_err(ApiError::internal)?,
    ))
}

pub(super) async fn save_extensions(
    SettingsHost(app): SettingsHost,
    Json(config): Json<ExtensionConfiguration>,
) -> Result<StatusCode, ApiError> {
    app.save_extension_configuration(config).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct SkillQuery {
    directory: Option<PathBuf>,
}
#[derive(Serialize)]
pub(super) struct SkillResponse {
    name: String,
    description: String,
}

pub(super) async fn skills(
    _host: SettingsHost,
    Query(query): Query<SkillQuery>,
) -> Result<Json<Vec<SkillResponse>>, ApiError> {
    let directory = query
        .directory
        .unwrap_or(std::env::current_dir().map_err(ApiError::internal)?);
    let skills = tokio::task::spawn_blocking(move || ash_agent::Skill::discover(&directory))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::from)?;
    Ok(Json(
        skills
            .into_iter()
            .map(|skill| SkillResponse {
                name: skill.name,
                description: skill.description,
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InstallSkillRequest {
    url: String,
    directory: Option<PathBuf>,
}

pub(super) async fn install_skills(
    SettingsHost(app): SettingsHost,
    Json(request): Json<InstallSkillRequest>,
) -> Result<Json<ash_app::SkillInstallation>, ApiError> {
    app.install_skills(&request.url, request.directory)
        .await
        .map(Json)
        .map_err(|error| ApiError::BadRequest(error.to_string()))
}

pub(super) async fn reload_skills(SettingsHost(app): SettingsHost) -> Result<StatusCode, ApiError> {
    app.reload_skills().await.map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DiscoverRequest {
    provider: String,
    base_url: Option<String>,
    api_key: Option<String>,
    protocol: Protocol,
}

#[derive(Deserialize, Serialize)]
pub(super) struct RemoteModel {
    id: String,
}
#[derive(Deserialize)]
struct ModelPage {
    data: Vec<RemoteModel>,
    #[serde(default)]
    has_more: bool,
    last_id: Option<String>,
}

pub(super) async fn discover(
    SettingsHost(app): SettingsHost,
    Json(request): Json<DiscoverRequest>,
) -> Result<Json<Vec<RemoteModel>>, ApiError> {
    let protocol = request.protocol;
    let key = app
        .provider_key(&request.provider, request.api_key.as_deref())
        .await
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let base = request
        .base_url
        .as_deref()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or(protocol.default_base_url())
        .trim_end_matches('/');
    let url = reqwest::Url::parse(&format!("{base}/v1/models"))
        .map_err(|_| ApiError::BadRequest("请输入有效的供应商地址".into()))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(ApiError::BadRequest(
            "供应商地址需要使用 http 或 https".into(),
        ));
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(ApiError::internal)?;
    let fetch = async {
        let mut models = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..20 {
            let mut page_url = url.clone();
            if matches!(protocol, Protocol::AnthropicMessages) {
                page_url.query_pairs_mut().append_pair("limit", "1000");
                if let Some(id) = &after {
                    page_url.query_pairs_mut().append_pair("after_id", id);
                }
            }
            let mut call = client.get(page_url);
            call = protocol.apply_auth(call, &key);
            let response = call
                .send()
                .await
                .map_err(|_| ApiError::BadRequest("无法连接供应商，请检查地址后重试".into()))?;
            if !response.status().is_success() {
                return Err(ApiError::BadRequest(format!(
                    "拉取模型失败（{}），请检查地址、密钥与权限",
                    response.status()
                )));
            }
            let page: ModelPage = response
                .json()
                .await
                .map_err(|_| ApiError::BadRequest("供应商返回的模型列表格式无法识别".into()))?;
            models.extend(page.data);
            match protocol {
                Protocol::Completions | Protocol::Responses => {}
                Protocol::AnthropicMessages if page.has_more => {
                    let next = page
                        .last_id
                        .ok_or_else(|| ApiError::BadRequest("模型列表缺少分页标记".into()))?;
                    if after.as_ref() == Some(&next) {
                        break;
                    }
                    after = Some(next);
                    continue;
                }
                Protocol::AnthropicMessages => {}
            }
            models.sort_by(|a, b| a.id.cmp(&b.id));
            models.dedup_by(|a, b| a.id == b.id);
            return Ok(Json(models));
        }
        Err(ApiError::BadRequest(
            "模型列表分页过多，请手动添加模型".into(),
        ))
    };
    tokio::time::timeout(Duration::from_secs(30), fetch)
        .await
        .map_err(|_| ApiError::BadRequest("拉取模型超时，请稍后重试".into()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_app::{App, AppConfig};
    use axum::{
        body::{to_bytes, Body, Bytes},
        extract::State,
        http::{header, HeaderMap, Method, Request, Uri},
        response::Response,
    };
    use serde_json::{json, Value};
    use std::sync::Mutex;
    use tokio::{io::AsyncWriteExt, net::TcpListener, task::JoinHandle};
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt;

    async fn serve_git_http(root: std::path::PathBuf) -> (std::net::SocketAddr, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let routes = Router::new()
                .fallback(git_http_fixture)
                .with_state(Arc::new(root));
            axum::serve(listener, routes).await.unwrap();
        });
        (address, server)
    }

    async fn git_http_fixture(
        State(root): State<Arc<std::path::PathBuf>>,
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
        let mut command = tokio::process::Command::new("git");
        command
            .arg("http-backend")
            .env("GIT_PROJECT_ROOT", root.as_path())
            .env("GIT_HTTP_EXPORT_ALL", "1")
            .env("PATH_INFO", uri.path())
            .env("QUERY_STRING", uri.query().unwrap_or_default())
            .env("REQUEST_METHOD", method.as_str())
            .env("CONTENT_LENGTH", body.len().to_string())
            .env("REMOTE_ADDR", "127.0.0.1")
            .env("SERVER_PROTOCOL", "HTTP/1.1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if let Some(value) = headers.get(header::CONTENT_TYPE) {
            command.env("CONTENT_TYPE", value.to_str().unwrap());
        }
        if let Some(value) = headers.get("Git-Protocol") {
            command.env("HTTP_GIT_PROTOCOL", value.to_str().unwrap());
        }
        let mut child = command.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        if !body.is_empty() {
            stdin.write_all(&body).await.unwrap();
        }
        drop(stdin);
        let output = child.wait_with_output().await.unwrap();
        assert!(
            output.status.success(),
            "git http-backend failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        git_http_response(output.stdout)
    }

    fn git_http_response(output: Vec<u8>) -> Response {
        let (header_end, body_start) = output
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .map(|index| (index, index + 4))
            .or_else(|| {
                output
                    .windows(2)
                    .position(|window| window == b"\n\n")
                    .map(|index| (index, index + 2))
            })
            .unwrap_or_else(|| panic!("git http-backend returned no CGI headers"));
        let headers = String::from_utf8_lossy(&output[..header_end]);
        let mut status = StatusCode::OK;
        let mut content_type = None;
        for line in headers.lines() {
            if let Some(value) = line.strip_prefix("Status: ") {
                let code = value.split_whitespace().next().unwrap();
                status = StatusCode::from_bytes(code.as_bytes()).unwrap();
            } else if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-type") {
                    content_type = Some(value.trim().to_owned());
                }
            }
        }
        let mut response = Response::builder()
            .status(status)
            .body(Body::from(output[body_start..].to_vec()))
            .unwrap();
        if let Some(value) = content_type {
            response
                .headers_mut()
                .insert(header::CONTENT_TYPE, value.parse().unwrap());
        }
        response
    }

    fn git(repository: &std::path::Path, arguments: &[&str]) {
        let output = std::process::Command::new("git")
            .current_dir(repository)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                repository.join(".git/ash-empty-config"),
            )
            .arg("-c")
            .arg("core.hooksPath=/dev/null")
            .args(arguments)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {} failed: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    async fn request(
        router: &Router,
        method: Method,
        path: &str,
        value: Value,
    ) -> (StatusCode, Value) {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::AUTHORIZATION, "Bearer settings-fixture")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(value.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                panic!(
                    "{path} returned {status}: {error}: {}",
                    String::from_utf8_lossy(&bytes)
                )
            })
        };
        (status, body)
    }

    #[tokio::test]
    async fn authenticated_host_discovers_models_with_the_saved_provider_key() {
        let fixture = tempfile::tempdir().unwrap();
        let data = fixture.path().join("data");
        let dist = fixture.path().join("dist");
        std::fs::create_dir(&data).unwrap();
        std::fs::create_dir(&dist).unwrap();
        std::fs::write(dist.join("index.html"), "settings fixture").unwrap();
        std::fs::write(
            data.join("model.yaml"),
            json!({"providers":{"fixture":{"api_key":"saved-fixture-key","models":{"model":{"protocol":"openai"}}}}})
                .to_string(),
        )
        .unwrap();
        let app = Arc::new(
            App::start_flat_host(
                AppConfig {
                    data_dir: data,
                    ..Default::default()
                },
                false,
            )
            .await
            .unwrap(),
        );
        let router = crate::authenticated_model_router(
            app.clone(),
            &dist,
            CancellationToken::new(),
            |headers| {
                headers
                    .get(header::AUTHORIZATION)
                    .is_some_and(|authorization| authorization == "Bearer settings-fixture")
            },
        )
        .unwrap();
        let remote = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = remote.local_addr().unwrap();
        let authorization = Arc::new(Mutex::new(None));
        let recorded = authorization.clone();
        let server = tokio::spawn(async move {
            axum::serve(
                remote,
                Router::new().route(
                    "/v1/models",
                    get(move |headers: HeaderMap| {
                        let recorded = recorded.clone();
                        async move {
                            *recorded.lock().unwrap() =
                                Some(headers[header::AUTHORIZATION].to_str().unwrap().to_owned());
                            Json(json!({"data":[{"id":"zeta"},{"id":"alpha"}]}))
                        }
                    }),
                ),
            )
            .await
            .unwrap();
        });
        let (status, models) = request(
            &router,
            Method::POST,
            "/api/settings/models/discover",
            json!({
                "provider":"fixture",
                "protocol":"openai",
                "base_url":format!("http://{address}"),
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(models, json!([{"id":"alpha"},{"id":"zeta"}]));
        assert_eq!(
            authorization.lock().unwrap().clone().as_deref(),
            Some("Bearer saved-fixture-key")
        );
        server.abort();
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn authenticated_host_installs_skills_from_a_local_http_repository() {
        let fixture = tempfile::tempdir().unwrap();
        let data = fixture.path().join("data");
        let dist = fixture.path().join("dist");
        std::fs::create_dir(&data).unwrap();
        std::fs::create_dir(&dist).unwrap();
        std::fs::write(dist.join("index.html"), "settings fixture").unwrap();
        std::fs::write(
            data.join("model.yaml"),
            json!({"providers":{"fixture":{"api_key":"fake-test-key","models":{"model":{"protocol":"openai"}}}}})
                .to_string(),
        )
        .unwrap();
        let app = Arc::new(
            App::start_flat_host(
                AppConfig {
                    data_dir: data,
                    ..Default::default()
                },
                false,
            )
            .await
            .unwrap(),
        );
        let router = crate::authenticated_model_router(
            app.clone(),
            &dist,
            CancellationToken::new(),
            |headers| {
                headers
                    .get(header::AUTHORIZATION)
                    .is_some_and(|authorization| authorization == "Bearer settings-fixture")
            },
        )
        .unwrap();
        let project = fixture.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let http_root = fixture.path().join("http");
        let repository = http_root.join("skills-repo");
        let skill = repository.join("review");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: review\ndescription: Local HTTP installation fixture\n---\nReview fixture",
        )
        .unwrap();
        std::fs::write(skill.join("reference.md"), "fixture reference").unwrap();
        git(&repository, &["init", "--quiet", "--initial-branch=main"]);
        git(&repository, &["add", "."]);
        git(
            &repository,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.test",
                "commit",
                "--quiet",
                "-m",
                "fixture",
            ],
        );
        let (address, server) = serve_git_http(http_root).await;
        let (status, installation) = request(
            &router,
            Method::POST,
            "/api/settings/skills",
            json!({
                "url":format!("http://{address}/skills-repo"),
                "directory":project.to_str().unwrap(),
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(installation["names"], json!(["review"]));
        let installed = project.join(".agents/skills");
        assert_eq!(
            installation["directory"].as_str(),
            Some(installed.to_str().unwrap())
        );
        assert!(std::fs::read_to_string(installed.join("review/SKILL.md"))
            .unwrap()
            .contains("Local HTTP installation fixture"));
        assert_eq!(
            std::fs::read_to_string(installed.join("review/reference.md")).unwrap(),
            "fixture reference"
        );
        let skills_url = reqwest::Url::parse_with_params(
            "http://fixture.test/api/settings/skills",
            [("directory", project.to_str().unwrap())],
        )
        .unwrap();
        let (status, skills) =
            request(&router, Method::GET, skills_url.as_str(), Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        assert!(skills
            .as_array()
            .unwrap()
            .iter()
            .any(|skill| skill["name"] == "review"));
        server.abort();
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn authenticated_settings_persist_and_reload_from_the_configured_directory() {
        let fixture = tempfile::tempdir().unwrap();
        let data = fixture.path().join("data");
        let dist = fixture.path().join("dist");
        std::fs::create_dir(&data).unwrap();
        std::fs::create_dir(&dist).unwrap();
        std::fs::write(dist.join("index.html"), "settings fixture").unwrap();
        let mut model_config = json!({"providers":{"fixture":{"api_key":"fake-test-key","models":{"first":{"protocol":"openai"},"second":{"protocol":"openai"}}}}});
        std::fs::write(data.join("model.yaml"), model_config.to_string()).unwrap();
        let config = AppConfig {
            data_dir: data.clone(),
            ..Default::default()
        };
        let app = Arc::new(App::start_flat_host(config.clone(), false).await.unwrap());
        let router = crate::authenticated_model_router(
            app.clone(),
            &dist,
            CancellationToken::new(),
            |headers| {
                headers
                    .get(header::AUTHORIZATION)
                    .is_some_and(|authorization| authorization == "Bearer settings-fixture")
            },
        )
        .unwrap();
        let (status, providers) =
            request(&router, Method::GET, "/api/settings/models", Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(providers["fixture"]["has_api_key"], true);
        assert!(providers["fixture"].get("api_key").is_none());
        model_config["providers"]["fixture"]["api_key"] = Value::Null;
        model_config["providers"]["fixture"]["models"]["second"]["name"] = json!("Refreshed");
        assert_eq!(
            request(&router, Method::PUT, "/api/settings/models", model_config)
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert!(std::fs::read_to_string(data.join("model.yaml"))
            .unwrap()
            .contains("fake-test-key"));
        assert!(app
            .list_models()
            .await
            .unwrap()
            .choices
            .iter()
            .any(|choice| choice.name == "Refreshed"));
        app.set_default_model("fixture/second".into())
            .await
            .unwrap();
        app.set_child_default_model(Some("fixture/first".into()))
            .await
            .unwrap();
        assert_eq!(app.list_models().await.unwrap().current, "fixture/second");

        let extensions = json!({"mcp_servers": [{"name":"fixture","command":"unused","args":[],"enabled":false}], "disabled_skills":["fixture-skill"]});
        assert_eq!(
            request(
                &router,
                Method::PUT,
                "/api/settings/extensions",
                extensions.clone()
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            request(
                &router,
                Method::GET,
                "/api/settings/extensions",
                Value::Null
            )
            .await
            .1["disabled_skills"],
            extensions["disabled_skills"]
        );
        assert!(std::fs::read_to_string(data.join("extensions.json"))
            .unwrap()
            .contains("fixture-skill"));
        let skill = fixture.path().join(".agents/skills/fixture-skill");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: fixture-skill\ndescription: Isolated settings test\n---\nFixture",
        )
        .unwrap();
        let skills_url = reqwest::Url::parse_with_params(
            "http://fixture.test/api/settings/skills",
            [("directory", fixture.path().to_str().unwrap())],
        )
        .unwrap();
        let (status, skills) =
            request(&router, Method::GET, skills_url.as_str(), Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        assert!(skills
            .as_array()
            .unwrap()
            .iter()
            .any(|skill| skill["name"] == "fixture-skill"));
        assert_eq!(
            request(
                &router,
                Method::POST,
                "/api/settings/skills/reload",
                Value::Null
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        app.shutdown().await.unwrap();
        let resumed = App::start_flat_host(config, true).await.unwrap();
        let defaults = resumed.model_defaults().await.unwrap();
        assert_eq!(defaults.model, "fixture/second");
        assert_eq!(defaults.child_model.as_deref(), Some("fixture/first"));
        resumed.shutdown().await.unwrap();
    }
}
