use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use ash_app::{ExtensionConfiguration, ModelConfiguration, ModelDefinition};
use ash_protocol::Protocol;
use axum::{
    extract::{Query, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};

use crate::{ApiError, WebState};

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
    State(state): State<WebState>,
) -> Result<Json<BTreeMap<String, ProviderResponse>>, ApiError> {
    let config = state
        .app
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
    State(state): State<WebState>,
    Json(config): Json<ModelConfiguration>,
) -> Result<StatusCode, ApiError> {
    state
        .app
        .save_model_configuration(config)
        .await
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn extensions(
    State(state): State<WebState>,
) -> Result<Json<ExtensionConfiguration>, ApiError> {
    Ok(Json(
        state
            .app
            .extension_configuration()
            .await
            .map_err(ApiError::internal)?,
    ))
}

pub(super) async fn save_extensions(
    State(state): State<WebState>,
    Json(config): Json<ExtensionConfiguration>,
) -> Result<StatusCode, ApiError> {
    state
        .app
        .save_extension_configuration(config)
        .await
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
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
    State(state): State<WebState>,
    Json(request): Json<InstallSkillRequest>,
) -> Result<Json<ash_app::SkillInstallation>, ApiError> {
    state
        .app
        .install_skills(&request.url, request.directory)
        .await
        .map(Json)
        .map_err(|error| ApiError::BadRequest(error.to_string()))
}

pub(super) async fn reload_skills(State(state): State<WebState>) -> Result<StatusCode, ApiError> {
    state.app.reload_skills().await.map_err(ApiError::from)?;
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
    State(state): State<WebState>,
    Json(request): Json<DiscoverRequest>,
) -> Result<Json<Vec<RemoteModel>>, ApiError> {
    let protocol = request.protocol;
    let key = state
        .app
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
