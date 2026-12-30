use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, OnceLock},
};

use anyhow::{Context, Result};
use ash_core::{
    ModelClient, ModelId, ModelRequest, ModelStream, PreparedModelRequest, ProtocolError,
    RequestEstimate, REQUEST_ESTIMATE_VERSION,
};
use ash_protocol::{create_adapter, ModelConfig, Protocol, ProviderConfig};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

use crate::config::AppConfig;
use ash_agent::DEFAULT_MAX_CONTEXT_TOKENS;

/// Persistent product defaults; an absent child model follows the ordinary default.
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ModelDefaults {
    pub model: String,
    pub child_model: Option<String>,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS), ts(rename = "Models"))]
#[derive(Debug, Clone, Serialize)]
pub struct ModelList {
    pub current: String,
    pub choices: Vec<ModelOption>,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct ModelOption {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub current: bool,
    pub recent: bool,
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub providers: BTreeMap<String, Provider>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub models: BTreeMap<String, Model>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub protocol: Protocol,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    pub name: Option<String>,
    pub context_window: Option<usize>,
    #[serde(default)]
    pub options: serde_json::Map<String, serde_json::Value>,
}

struct Entry {
    name: String,
    model_id: ModelId,
    context_window: usize,
    provider: ProviderConfig,
    client: OnceLock<Arc<BoundModel>>,
}

/// One prepared client and its provider model ID, independent of the catalog.
struct BoundModel {
    api_model: ModelId,
    client: Arc<dyn ModelClient>,
}

impl BoundModel {
    fn provider_request(&self, mut request: ModelRequest) -> ModelRequest {
        request.model = self.api_model.clone();
        request
    }
}

impl ModelClient for BoundModel {
    fn output_reserve(&self) -> Option<u32> {
        self.client.output_reserve()
    }

    fn prepare(&self, request: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
        self.client.prepare(self.provider_request(request))
    }

    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.client.stream(self.provider_request(request))
    }
}

/// Execution metadata resolved from one configured route and its prepared client.
pub(crate) struct ExecutionModel {
    pub client: Arc<dyn ModelClient>,
    #[cfg(test)]
    pub api_model: String,
    #[cfg(test)]
    pub continuation_protocol: &'static str,
    pub context_window: usize,
    #[cfg(test)]
    pub input_budget: usize,
}

impl Entry {
    fn is_setup(&self, id: &str) -> bool {
        id == SETUP_ID
            && self.name == SETUP_NAME
            && self.provider.api_key.expose_secret().is_empty()
    }

    fn bind(&self, client: Arc<dyn ModelClient>) -> Arc<BoundModel> {
        Arc::new(BoundModel {
            api_model: self.model_id.clone(),
            client,
        })
    }

    fn input_budget(&self, client: &dyn ModelClient) -> usize {
        RequestEstimate {
            input_tokens: 0,
            output_reserve: client.output_reserve(),
            payload_bytes: None,
            version: REQUEST_ESTIMATE_VERSION,
        }
        .input_budget(self.context_window)
    }
}

#[derive(Default)]
pub struct Models {
    entries: BTreeMap<String, Entry>,
}

/// The current configuration is shared by admission and execution. Executions
/// take a snapshot; replacements are ordered by the Store writer.
pub(crate) struct Catalog {
    pub(crate) models: Arc<Models>,
    pub(crate) selected: String,
}
pub(crate) type SharedCatalog = Arc<parking_lot::RwLock<Catalog>>;

impl Models {
    pub fn load(config: &AppConfig) -> Result<Arc<Self>> {
        let path = config.data_dir.join("model.yaml");
        let loaded = read_config(&path)?;
        let models = Self::from_config(loaded)
            .with_context(|| format!("invalid configuration: {}", path.display()))?;
        Ok(Arc::new(models))
    }

    pub(crate) fn select(&self, explicit: Option<&str>, saved: Option<&str>) -> Result<String> {
        let selected = explicit
            .or_else(|| saved.filter(|id| self.entries.contains_key(*id)))
            .or_else(|| self.entries.keys().next().map(String::as_str))
            .context("no models configured")?;
        self.entry(selected)?;
        if let Some(saved) = saved.filter(|saved| explicit.is_none() && *saved != selected) {
            tracing::warn!(
                saved,
                selected,
                "saved model no longer exists; using first configured model"
            );
        }
        Ok(selected.to_owned())
    }

    pub fn from_config(config: Config) -> Result<Self> {
        let mut entries = BTreeMap::new();
        for (provider_id, provider) in config.providers {
            anyhow::ensure!(
                !provider_id.trim().is_empty() && !provider_id.contains('/'),
                "provider names must be nonempty and cannot contain '/'"
            );
            for (id, model) in provider.models {
                anyhow::ensure!(!id.trim().is_empty(), "model names cannot be empty");
                let reference = format!("{provider_id}/{id}");
                let base_url = validate_url(
                    provider.base_url.as_deref(),
                    &reference,
                    "provider base_url",
                )?;
                let endpoint =
                    validate_url(model.endpoint.as_deref(), &reference, "model endpoint")?;
                entries.insert(
                    reference.clone(),
                    Entry {
                        name: model.name.unwrap_or_else(|| id.clone()),
                        model_id: ModelId::new(id),
                        context_window: resolve_context_window(model.context_window)
                            .with_context(|| format!("{reference}: invalid context_window"))?,
                        provider: ProviderConfig {
                            protocol: model.protocol,
                            base_url: base_url.clone(),
                            endpoint,
                            api_key: SecretString::from(
                                provider.api_key.clone().unwrap_or_default(),
                            ),
                            model_config: ModelConfig::from_options(model.options)
                                .with_context(|| format!("{reference}: invalid options"))?,
                        },
                        client: OnceLock::new(),
                    },
                );
            }
        }
        // The setup example must never displace a configured model, even by sort order.
        if entries.len() > 1 {
            entries.retain(|id, entry| !entry.is_setup(id));
        }
        anyhow::ensure!(
            !entries.is_empty(),
            "no models configured; add providers and models to model.yaml"
        );
        Ok(Self { entries })
    }

    /// Install an external model capability before opening the application host.
    pub fn with_client(mut self, id: &str, client: Arc<dyn ModelClient>) -> Result<Self> {
        let entry = self.entries.get_mut(id).context("unknown model")?;
        entry.client = OnceLock::from(entry.bind(client));
        Ok(self)
    }

    fn entry(&self, id: &str) -> Result<&Entry> {
        self.entries
            .get(id)
            .with_context(|| format!("unknown model '{id}'; use a configured provider/model"))
    }

    fn prepare_entry(&self, id: &str) -> Result<(&Entry, &Arc<BoundModel>)> {
        let entry = self.entry(id)?;
        let client = match entry.client.get() {
            Some(client) => client,
            None => {
                anyhow::ensure!(!entry.is_setup(id), "请先在设置中配置模型或编辑 model.yaml");
                let mut provider = entry.provider.clone();
                provider.api_key = resolve_key(provider.api_key.expose_secret())
                    .with_context(|| format!("cannot configure model '{id}'"))?;
                entry
                    .client
                    .get_or_init(|| entry.bind(create_adapter(provider)))
            }
        };
        Ok((entry, client))
    }

    pub fn prepare(&self, id: &str) -> Result<()> {
        self.prepare_entry(id).map(|_| ())
    }

    pub(crate) fn prepare_execution_model(&self, id: &str) -> Result<ExecutionModel> {
        let (entry, client) = self.prepare_entry(id)?;
        Ok(ExecutionModel {
            client: client.clone(),
            #[cfg(test)]
            api_model: client.api_model.to_string(),
            #[cfg(test)]
            continuation_protocol: entry.provider.protocol.continuation_protocol(),
            context_window: entry.context_window,
            #[cfg(test)]
            input_budget: entry.input_budget(client.as_ref()),
        })
    }

    pub fn context_window(&self, id: &str) -> Result<usize> {
        Ok(self.entry(id)?.context_window)
    }

    /// Input occupancy available after the prepared client's output cap and safety margin.
    pub fn input_budget(&self, id: &str) -> Result<usize> {
        let entry = self.entry(id)?;
        let client = entry
            .client
            .get()
            .context("model connection has not been prepared")?;
        Ok(entry.input_budget(client.as_ref()))
    }

    pub fn choices(&self, current: &str, recent: &[String]) -> Vec<ModelOption> {
        let mut choices = self
            .entries
            .iter()
            .map(|(id, entry)| ModelOption {
                id: id.clone(),
                name: entry.name.clone(),
                provider: provider_id(id).to_owned(),
                current: id == current,
                recent: recent.contains(id),
            })
            .collect::<Vec<_>>();
        choices.sort_by_key(|item| {
            (
                recent
                    .iter()
                    .position(|id| id == &item.id)
                    .unwrap_or(usize::MAX),
                item.id.clone(),
            )
        });
        choices
    }

    fn route(&self, model: &ModelId) -> Result<&BoundModel, ProtocolError> {
        let entry = self
            .entry(model.as_str())
            .map_err(|error| ProtocolError::InvalidRequest(error.to_string()))?;
        entry.client.get().map(Arc::as_ref).ok_or_else(|| {
            ProtocolError::InvalidRequest("model connection has not been prepared".into())
        })
    }
}

// External SDK callers can still route individual requests through the catalog.
impl ModelClient for Models {
    fn prepare(&self, request: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
        self.route(&request.model)?.prepare(request)
    }

    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.route(&request.model)?.stream(request)
    }
}

fn provider_id(id: &str) -> &str {
    id.split_once('/').map_or("", |(provider, _)| provider)
}

pub(crate) fn resolve_key(value: &str) -> Result<SecretString> {
    let key = if let Some(name) = value
        .strip_prefix("{env:")
        .and_then(|value| value.strip_suffix('}'))
    {
        env_value(name).with_context(|| format!("environment variable {name} is not set"))?
    } else {
        value.to_owned()
    };
    anyhow::ensure!(!key.trim().is_empty(), "API key is empty");
    Ok(SecretString::from(key))
}

const SETUP_ID: &str = "setup/model";
const SETUP_NAME: &str = "请在设置中配置真实模型";

pub(crate) fn initialize_config(directory: &Path) -> Result<()> {
    use std::io::Write;

    let path = directory.join("model.yaml");
    if path.try_exists()? {
        return Ok(());
    }
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    write!(
        file,
        "providers:
  setup:
    base_url: https://api.example.com
    models:
      model:
        protocol: openai
        name: {SETUP_NAME}
"
    )?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.error.into()),
    }
}

pub(crate) fn read_config(path: &Path) -> Result<Config> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_yaml::from_str(&text)
            .with_context(|| format!("invalid configuration: {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn validate_url(value: Option<&str>, reference: &str, field: &str) -> Result<Option<String>> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    ash_protocol::validate_http_endpoint(value)
        .map_err(|error| anyhow::anyhow!("{reference}: invalid {field}: {error}"))?;
    Ok(Some(value.to_owned()))
}

fn resolve_context_window(configured: Option<usize>) -> Result<usize> {
    let value = configured.unwrap_or(DEFAULT_MAX_CONTEXT_TOKENS);
    if value == 0 {
        anyhow::bail!("context_window must be a positive integer");
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(model_id: &str, key: &str) -> Entry {
        Entry {
            name: model_id.into(),
            model_id: ModelId::new(model_id),
            context_window: 200_000,
            provider: ProviderConfig {
                protocol: Protocol::Responses,
                base_url: None,
                endpoint: None,
                api_key: SecretString::from(key),
                model_config: ModelConfig::default(),
            },
            client: OnceLock::new(),
        }
    }

    #[tokio::test]
    async fn configured_route_sends_native_options_and_api_id_to_its_endpoint() {
        use futures::StreamExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let (headers, body) = loop {
                let mut chunk = [0; 4096];
                let count = socket.read(&mut chunk).await.unwrap();
                assert_ne!(count, 0);
                bytes.extend_from_slice(&chunk[..count]);
                let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") else {
                    continue;
                };
                let headers = String::from_utf8(bytes[..end].to_vec()).unwrap();
                let length: usize = headers
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length: ")
                            .map(str::to_owned)
                    })
                    .unwrap()
                    .parse()
                    .unwrap();
                if bytes.len() >= end + 4 + length {
                    let body: serde_json::Value =
                        serde_json::from_slice(&bytes[end + 4..end + 4 + length]).unwrap();
                    break (headers, body);
                }
            };
            let response = "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[]}}\n\n";
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", response.len(), response).as_bytes()).await.unwrap();
            (headers, body)
        });
        let config: Config = serde_yaml::from_str(&format!(
            r#"
providers:
  gateway:
    base_url: http://{address}
    api_key: local-test-key
    models:
      actual/model:
        name: Coding Display
        protocol: openai-responses
        options:
          reasoning: {{effort: high}}
"#
        ))
        .unwrap();
        let models = Models::from_config(config).unwrap();
        models.prepare("gateway/actual/model").unwrap();
        let session_id = ash_core::SessionId::new();
        let stream = models
            .stream(ModelRequest {
                model: ModelId::new("gateway/actual/model"),
                session_id: Some(session_id),
                system: None,
                context: Default::default(),
                tools: vec![],
                max_tokens: None,
            })
            .unwrap();
        let events = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            stream.collect::<Vec<_>>(),
        )
        .await
        .unwrap();
        assert!(events.iter().all(Result::is_ok));
        let (headers, body) = server.await.unwrap();
        assert!(headers.starts_with("POST /v1/responses HTTP/1.1"));
        assert!(headers
            .to_ascii_lowercase()
            .contains("authorization: bearer local-test-key"));
        assert_eq!(body["model"], "actual/model");
        assert_eq!(body["prompt_cache_key"], session_id.to_string());
        assert_eq!(body["reasoning"]["effort"], "high");
    }

    #[test]
    fn rejects_invalid_configured_urls_before_building_models() {
        for (field, value) in [
            ("endpoint", "not-a-url"),
            ("endpoint", "ftp://example.test"),
            ("base_url", "https://user:pass@example.test"),
        ] {
            let yaml = if field == "endpoint" {
                format!(
                    "providers:\n  p:\n    base_url: https://example.test\n    models:\n      m:\n        protocol: openai\n        endpoint: {value}\n"
                )
            } else {
                format!(
                    "providers:\n  p:\n    base_url: {value}\n    models:\n      m:\n        protocol: openai\n"
                )
            };
            let config: Config = serde_yaml::from_str(&yaml).unwrap();
            assert!(Models::from_config(config).is_err(), "{field}: {value}");
        }
    }

    #[test]
    fn models_without_endpoint_keep_using_provider_base_url() {
        let config: Config = serde_yaml::from_str(
            "providers:\n  p:\n    base_url: https://example.test/root\n    models:\n      m:\n        protocol: openai\n",
        )
        .unwrap();
        let models = Models::from_config(config).unwrap();
        let entry = models.entry("p/m").unwrap();
        assert_eq!(entry.provider.endpoint, None);
        assert_eq!(
            entry.provider.base_url.as_deref(),
            Some("https://example.test/root")
        );
    }

    #[test]
    fn models_without_provider_url_use_protocol_default() {
        let config: Config = serde_yaml::from_str(
            "providers:\n  p:\n    models:\n      m:\n        protocol: openai\n",
        )
        .unwrap();
        let models = Models::from_config(config).unwrap();
        let entry = models.entry("p/m").unwrap();
        assert_eq!(entry.provider.base_url, None);
        assert_eq!(entry.provider.endpoint, None);
        assert_eq!(
            entry.provider.protocol.default_base_url(),
            "https://api.openai.com"
        );
    }

    #[test]
    fn configuration_is_complete_without_cli_or_implicit_environment_overrides() {
        let config: Config = serde_yaml::from_str(
            r#"
providers:
  gateway:
    base_url: https://example.test
    api_key: "{env:EXPLICIT_KEY}"
    models:
      coding:
        endpoint: https://example.test/custom
        protocol: openai-responses
        name: Coding Display
        context_window: 32000
        options:
          reasoning: {effort: high}
"#,
        )
        .unwrap();
        let models = Models::from_config(config).unwrap();
        let entry = models.entry("gateway/coding").unwrap();
        assert_eq!(entry.model_id.as_str(), "coding");
        assert_eq!(entry.name, "Coding Display");
        assert_eq!(entry.context_window, 32000);
        assert_eq!(entry.provider.protocol, Protocol::Responses);
        assert_eq!(
            entry.provider.base_url.as_deref(),
            Some("https://example.test")
        );
        assert_eq!(
            entry.provider.endpoint.as_deref(),
            Some("https://example.test/custom")
        );
        assert_eq!(entry.provider.api_key.expose_secret(), "{env:EXPLICIT_KEY}");
        assert!(entry.client.get().is_none());
        assert!(models.entry("actual").is_err());
        assert!(Models::from_config(Config::default()).is_err());
    }

    #[test]
    fn models_under_one_provider_choose_independent_protocols() {
        let config: Config = serde_yaml::from_str(
            r#"
providers:
  gateway:
    base_url: https://example.test
    api_key: shared-key
    models:
      responses:
        protocol: openai-responses
      chat:
        protocol: openai
      messages:
        protocol: anthropic
"#,
        )
        .unwrap();
        let models = Models::from_config(config).unwrap();
        for (id, protocol) in [
            ("responses", Protocol::Responses),
            ("chat", Protocol::Completions),
            ("messages", Protocol::AnthropicMessages),
        ] {
            let entry = models.entry(&format!("gateway/{id}")).unwrap();
            assert_eq!(entry.provider.protocol, protocol);
            assert_eq!(
                entry.provider.base_url.as_deref(),
                Some("https://example.test")
            );
            assert_eq!(entry.provider.api_key.expose_secret(), "shared-key");
        }
        assert!(serde_yaml::from_str::<Config>("providers: {p: {models: {m: {}}}}").is_err());
        assert!(serde_yaml::from_str::<Config>(
            "providers: {p: {protocol: openai, models: {m: {protocol: openai}}}}"
        )
        .is_err());
    }

    #[test]
    fn model_key_is_the_api_id_and_default_display_name() {
        let config: Config =
            serde_yaml::from_str("providers: {p: {models: {vendor/model: {protocol: openai}}}}")
                .unwrap();
        let models = Models::from_config(config).unwrap();
        let entry = models.entry("p/vendor/model").unwrap();
        assert_eq!(entry.model_id.as_str(), "vendor/model");
        assert_eq!(entry.name, "vendor/model");
        assert_eq!(
            models.choices("p/vendor/model", &[])[0].name,
            "vendor/model"
        );
        assert_eq!(models.choices("p/vendor/model", &[])[0].provider, "p");
        assert!(serde_yaml::from_str::<Config>(
            "providers: {p: {models: {m: {protocol: openai, model_id: other}}}}"
        )
        .is_err());
        let empty: Config =
            serde_yaml::from_str("providers: {p: {models: {'': {protocol: openai}}}}").unwrap();
        assert!(Models::from_config(empty).is_err());
    }

    #[test]
    fn loads_only_model_yaml_without_preparing_credentials() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("ash.yaml"),
            "invalid old configuration",
        )
        .unwrap();
        let path = directory.path().join("model.yaml");
        let config = AppConfig {
            data_dir: directory.path().into(),
            ..Default::default()
        };
        assert!(Models::load(&config).is_err());
        assert!(!path.exists());
        std::fs::write(
            path,
            "providers: {gateway: {models: {vendor/model: {protocol: openai, name: Coding}}}}",
        )
        .unwrap();
        let models = Models::load(&config).unwrap();
        let choices = models.choices("gateway/vendor/model", &[]);
        assert_eq!(choices[0].id, "gateway/vendor/model");
        assert_eq!(choices[0].name, "Coding");
        assert_eq!(choices[0].provider, "gateway");
        assert!(models.entries["gateway/vendor/model"]
            .client
            .get()
            .is_none());
    }

    #[test]
    fn model_yaml_rejects_the_runtime_selection_field() {
        assert!(serde_yaml::from_str::<Config>(
            "model: gateway/coding\nproviders: {gateway: {models: {coding: {protocol: openai}}}}"
        )
        .is_err());
    }

    #[test]
    fn missing_model_yaml_does_not_read_ash_yaml() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("ash.yaml");
        let old = "providers: {gateway: {models: {coding: {protocol: openai}}}}";
        std::fs::write(&path, old).unwrap();
        let error = Models::load(&AppConfig {
            data_dir: directory.path().into(),
            ..Default::default()
        })
        .err()
        .unwrap();
        assert!(error.to_string().contains("model.yaml"));
        assert_eq!(std::fs::read_to_string(path).unwrap(), old);
    }

    #[test]
    fn setup_example_yields_to_a_real_model_even_if_it_sorts_last() {
        let directory = tempfile::tempdir().unwrap();
        initialize_config(directory.path()).unwrap();
        let path = directory.path().join("model.yaml");
        let mut config = read_config(&path).unwrap();
        let setup = Models::from_config(config.clone()).unwrap();
        assert!(setup
            .prepare("setup/model")
            .unwrap_err()
            .to_string()
            .contains("model.yaml"));
        let real = serde_yaml::from_str("models: {coding: {protocol: openai}}").unwrap();
        config.providers.insert("z".into(), real);
        let models = Models::from_config(config).unwrap();
        assert_eq!(
            models.select(None, Some("setup/model")).unwrap(),
            "z/coding"
        );
    }

    #[test]
    fn invalid_model_yaml_never_falls_back_to_legacy_configuration() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("ash.yaml"),
            "providers: {old: {models: {m: {protocol: openai}}}}",
        )
        .unwrap();
        let path = directory.path().join("model.yaml");
        let config = AppConfig {
            data_dir: directory.path().into(),
            ..Default::default()
        };
        for contents in [
            "providers: [",
            "providers: {}",
            "providers: {new: {models: {m: {protocol: typo}}}}",
            "providers: {new: {models: {m: {protocol: openai, context_window: 0}}}}",
        ] {
            std::fs::write(&path, contents).unwrap();
            let error = Models::load(&config).err().unwrap();
            assert!(error.to_string().contains("model.yaml"));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(Models::load(&config)
            .err()
            .unwrap()
            .to_string()
            .contains("model.yaml"));
    }

    #[test]
    fn reads_yaml_comments_native_options_and_rejects_typos() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("model.yaml");
        assert!(read_config(&path).unwrap().providers.is_empty());
        std::fs::write(&path, "providers:\n  gateway:\n    api_key: '{env:TEST_KEY}' # resolved only when selected\n    models:\n      coding:\n        protocol: openai-responses\n        name: Coding Display\n        options:\n          reasoning: {effort: high}\n").unwrap();
        let config = read_config(&path).unwrap();
        assert_eq!(
            config.providers["gateway"].models["coding"].options["reasoning"]["effort"],
            "high"
        );
        std::fs::write(&path, "modle: gateway/coding").unwrap();
        assert!(read_config(&path).is_err());
        std::fs::write(&path, "providers: {p: {models: {m: {protocol: typo}}}}").unwrap();
        assert!(read_config(&path).is_err());
    }

    #[test]
    fn missing_or_removed_selection_uses_the_first_model() {
        let models = Models {
            entries: BTreeMap::from([
                ("a/m".into(), entry("m", "test")),
                ("b/m".into(), entry("m", "test")),
            ]),
        };
        assert_eq!(models.select(None, Some("removed/m")).unwrap(), "a/m");
        assert_eq!(models.select(None, None).unwrap(), "a/m");
        assert!(models.select(Some("m"), None).is_err());
    }

    #[test]
    fn explicit_selection_then_saved_selection_then_first_model() {
        let models = Models {
            entries: BTreeMap::from([
                ("a/m".into(), entry("m", "test")),
                ("b/m".into(), entry("m", "test")),
            ]),
        };
        assert_eq!(models.select(Some("a/m"), Some("b/m")).unwrap(), "a/m");
        assert_eq!(models.select(None, Some("b/m")).unwrap(), "b/m");
    }

    #[test]
    fn deleting_a_providers_last_model_does_not_hide_other_providers() {
        let config: Config = serde_yaml::from_str(
            "providers: {old: {models: {}}, new: {models: {m: {protocol: openai}}}}",
        )
        .unwrap();
        let models = Models::from_config(config).unwrap();
        assert_eq!(models.select(None, Some("old/m")).unwrap(), "new/m");
        let empty = serde_yaml::from_str("providers: {old: {models: {}}}").unwrap();
        assert!(Models::from_config(empty).is_err());
    }

    #[test]
    fn context_window_is_runtime_metadata() {
        let models = Models {
            entries: BTreeMap::from([("p/m".into(), entry("m", "test"))]),
        };
        assert_eq!(models.context_window("p/m").unwrap(), 200_000);
        assert!(models.entries["p/m"].client.get().is_none());
    }

    #[test]
    fn unused_provider_credentials_are_not_required() {
        let models = Models {
            entries: BTreeMap::from([
                ("a/m".into(), entry("m", "test")),
                (
                    "b/m".into(),
                    entry("m", "{env:ASH_TEST_MISSING_KEY_6C0E853B}"),
                ),
            ]),
        };
        models.prepare("a/m").unwrap();
        let first = models.entries["a/m"].client.get().unwrap().clone();
        models.prepare("a/m").unwrap();
        assert!(Arc::ptr_eq(
            &first,
            models.entries["a/m"].client.get().unwrap()
        ));
        assert!(models.entries["b/m"].client.get().is_none());
        assert!(models.prepare("b/m").is_err());
    }

    #[test]
    fn routes_identical_api_ids_to_distinct_clients() {
        struct Capture(std::sync::Mutex<Vec<String>>);
        impl ModelClient for Capture {
            fn prepare(
                &self,
                request: ModelRequest,
            ) -> Result<PreparedModelRequest<'_>, ProtocolError> {
                assert_eq!(request.model.as_str(), "actual/model");
                Ok(PreparedModelRequest::with_estimate(
                    ash_core::RequestEstimate {
                        input_tokens: 123,
                        output_reserve: None,
                        payload_bytes: None,
                        version: ash_core::REQUEST_ESTIMATE_VERSION,
                    },
                    move || self.stream(request.clone()),
                ))
            }

            fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
                self.0.lock().unwrap().push(request.model.to_string());
                Ok(Box::pin(futures::stream::empty()))
            }
        }
        let a = Arc::new(Capture(Default::default()));
        let b = Arc::new(Capture(Default::default()));
        let models = Models {
            entries: BTreeMap::from([
                ("a/actual/model".into(), entry("actual/model", "test")),
                ("b/actual/model".into(), entry("actual/model", "test")),
            ]),
        }
        .with_client("a/actual/model", a.clone())
        .unwrap()
        .with_client("b/actual/model", b.clone())
        .unwrap();
        for id in ["a/actual/model", "b/actual/model", "a/actual/model"] {
            let request = ModelRequest {
                model: ModelId::new(id),
                session_id: None,
                system: None,
                context: Default::default(),
                tools: vec![],
                max_tokens: None,
            };
            let prepared = ModelClient::prepare(&models, request).unwrap();
            assert_eq!(prepared.estimated_tokens(), 123);
            let _stream = prepared.stream().unwrap();
        }
        assert_eq!(*a.0.lock().unwrap(), ["actual/model", "actual/model"]);
        assert_eq!(*b.0.lock().unwrap(), ["actual/model"]);
    }

    #[test]
    fn bound_client_keeps_its_selected_reserve_and_provider_id_without_the_catalog() {
        struct External(u32);
        impl ModelClient for External {
            fn output_reserve(&self) -> Option<u32> {
                Some(self.0)
            }

            fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
                assert_eq!(request.model.as_str(), "actual/model");
                Ok(Box::pin(futures::stream::empty()))
            }
        }
        let route = "chosen/actual/model";
        let models = Models {
            entries: BTreeMap::from([
                (route.into(), entry("actual/model", "")),
                ("other/actual/model".into(), entry("actual/model", "")),
            ]),
        }
        .with_client(route, Arc::new(External(4321)))
        .unwrap()
        .with_client("other/actual/model", Arc::new(External(1234)))
        .unwrap();
        let execution = models.prepare_execution_model(route).unwrap();
        assert_eq!(execution.api_model, "actual/model");
        let client = execution.client;
        drop(models);

        assert_eq!(client.output_reserve(), Some(4321));
        let request = ModelRequest {
            model: ModelId::new(route),
            session_id: None,
            system: None,
            context: Default::default(),
            tools: vec![],
            max_tokens: None,
        };
        let prepared = client.prepare(request.clone()).unwrap();
        assert_eq!(prepared.estimate().output_reserve, Some(4321));
        let _stream = prepared.stream().unwrap();
        let _stream = client.stream(request).unwrap();
    }

    #[test]
    fn input_budget_uses_the_prepared_protocol_output_cap_and_shared_margin() {
        for (protocol, options) in [
            (
                Protocol::Responses,
                serde_json::json!({"max_output_tokens": 4000}),
            ),
            (
                Protocol::Completions,
                serde_json::json!({"max_tokens": 4000}),
            ),
            (
                Protocol::Completions,
                serde_json::json!({"max_tokens": 2000, "max_completion_tokens": 4000}),
            ),
            (
                Protocol::AnthropicMessages,
                serde_json::json!({"max_tokens": 4000}),
            ),
        ] {
            let models = Models::from_config(
                serde_json::from_value(serde_json::json!({
                    "providers": {"p": {"api_key": "test", "models": {"m": {
                        "protocol": protocol,
                        "context_window": 200000,
                        "options": options,
                    }}}}
                }))
                .unwrap(),
            )
            .unwrap();
            assert!(models.input_budget("p/m").is_err());
            let execution = models.prepare_execution_model("p/m").unwrap();
            assert_eq!(execution.api_model, "m");
            assert_eq!(execution.client.output_reserve(), Some(4000));
            assert_eq!(execution.context_window, 200_000);
            if protocol == Protocol::Responses {
                assert_eq!(execution.continuation_protocol, "responses");
            }
            assert_eq!(execution.input_budget, 194976);
            assert_eq!(models.input_budget("p/m").unwrap(), execution.input_budget);
        }
    }

    #[test]
    fn input_budget_for_external_clients_keeps_the_unknown_output_cap() {
        struct External;
        impl ModelClient for External {
            fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
                Ok(Box::pin(futures::stream::empty()))
            }
        }
        let models = Models {
            entries: BTreeMap::from([("p/m".into(), entry("m", "test"))]),
        }
        .with_client("p/m", Arc::new(External))
        .unwrap();
        assert_eq!(models.input_budget("p/m").unwrap(), 198976);
    }

    #[test]
    fn model_context_limit_uses_default_and_requires_positive_value() {
        assert_eq!(resolve_context_window(None).unwrap(), 1_000_000);
        assert_eq!(resolve_context_window(Some(64_000)).unwrap(), 64_000);
        assert!(resolve_context_window(Some(0)).is_err());
    }

    #[test]
    fn protocol_names_have_one_parser() {
        for protocol in [
            Protocol::AnthropicMessages,
            Protocol::Completions,
            Protocol::Responses,
        ] {
            let name = protocol.to_string();
            assert_eq!(name.parse::<Protocol>().unwrap(), protocol);
        }
    }
}
