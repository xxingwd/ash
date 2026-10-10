use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use anyhow::{Context, Result};
use ash_core::{
    ModelClient, ModelId, ModelRequest, ModelRequestRef, ModelStream, PreparedModelRequest,
    ProtocolError,
};
use ash_protocol::{create_adapter, ModelConfig, Protocol, ProviderConfig};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;

use crate::config::AppConfig;
use ash_agent::DEFAULT_MAX_CONTEXT_TOKENS;

#[derive(Debug, Clone)]
pub struct ModelOption {
    pub id: String,
    pub name: String,
    pub current: bool,
    pub recent: bool,
}

#[derive(Debug, Clone)]
pub struct ModelSelection {
    pub name: String,
    pub provider: String,
    pub protocol: String,
    pub context_window: usize,
}

pub trait ModelCatalog: Send + Sync {
    fn choices(&self, current: &str) -> Vec<ModelOption>;
    fn resolve(&self, id: &str) -> Result<ModelSelection>;
    fn remember(&self, id: String) -> futures::future::BoxFuture<'static, Result<()>>;
}

pub(crate) struct Catalog {
    pub models: Arc<Models>,
    pub recent: Arc<tokio::sync::Mutex<()>>,
    pub values: Arc<std::sync::RwLock<Vec<String>>>,
    pub data_dir: PathBuf,
}

impl ModelCatalog for Catalog {
    fn choices(&self, current: &str) -> Vec<ModelOption> {
        self.models.choices(
            current,
            &self
                .values
                .read()
                .unwrap_or_else(|error| error.into_inner()),
        )
    }
    fn resolve(&self, id: &str) -> Result<ModelSelection> {
        self.models.prepare(id)?;
        Ok(ModelSelection {
            name: self.models.display_name(id)?,
            provider: self.models.provider_name(id)?,
            protocol: self.models.protocol(id)?,
            context_window: self.models.context_window(id)?,
        })
    }
    fn remember(&self, id: String) -> futures::future::BoxFuture<'static, Result<()>> {
        let gate = self.recent.clone();
        let values = self.values.clone();
        let data_dir = self.data_dir.clone();
        Box::pin(async move {
            let _guard = gate.lock().await;
            let mut recent = values
                .read()
                .unwrap_or_else(|error| error.into_inner())
                .clone();
            let result = remember_at(&mut recent, &id, data_dir).await;
            *values.write().unwrap_or_else(|error| error.into_inner()) = recent;
            result
        })
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    model: Option<String>,
    #[serde(default)]
    providers: BTreeMap<String, Provider>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Provider {
    base_url: Option<String>,
    api_key: Option<String>,
    models: BTreeMap<String, Model>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Model {
    protocol: Protocol,
    name: Option<String>,
    context_window: Option<usize>,
    #[serde(default)]
    options: serde_json::Map<String, serde_json::Value>,
}

struct Entry {
    name: String,
    model_id: ModelId,
    context_window: usize,
    provider: ProviderConfig,
    client: OnceLock<Arc<dyn ModelClient>>,
}

#[derive(Default)]
pub struct Models {
    entries: BTreeMap<String, Entry>,
}

impl Models {
    pub fn load(config: &AppConfig) -> Result<(Arc<Self>, String, Vec<String>)> {
        let path = config.data_dir.join("ash.yaml");
        let loaded = read_config(&path)?;
        let recent = read_recent(&config.data_dir.join("model.json"))?;
        let explicit = config.model.clone();
        let default = loaded.model.clone();
        let models = Self::from_config(loaded)
            .with_context(|| format!("invalid configuration: {}", path.display()))?;
        let selected = select_model(explicit, default, &recent, &models.entries)?;
        Ok((Arc::new(models), selected, recent))
    }

    fn from_config(config: Config) -> Result<Self> {
        let mut entries = BTreeMap::new();
        for (provider_id, provider) in config.providers {
            anyhow::ensure!(
                !provider_id.trim().is_empty() && !provider_id.contains('/'),
                "provider names must be nonempty and cannot contain '/'"
            );
            anyhow::ensure!(
                !provider.models.is_empty(),
                "provider {provider_id} has no models"
            );
            for (id, model) in provider.models {
                anyhow::ensure!(!id.trim().is_empty(), "model names cannot be empty");
                let reference = format!("{provider_id}/{id}");
                entries.insert(
                    reference.clone(),
                    Entry {
                        name: model.name.unwrap_or_else(|| id.clone()),
                        model_id: ModelId::new(id),
                        context_window: resolve_context_window(model.context_window)
                            .with_context(|| format!("{reference}: invalid context_window"))?,
                        provider: ProviderConfig {
                            protocol: model.protocol,
                            base_url: provider.base_url.clone(),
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
        anyhow::ensure!(
            !entries.is_empty(),
            "no models configured; add providers and models to ash.yaml"
        );
        Ok(Self { entries })
    }

    fn entry(&self, id: &str) -> Result<&Entry> {
        self.entries
            .get(id)
            .with_context(|| format!("unknown model '{id}'; use a configured provider/model"))
    }

    pub fn prepare(&self, id: &str) -> Result<()> {
        let entry = self.entry(id)?;
        if entry.client.get().is_none() {
            let mut provider = entry.provider.clone();
            provider.api_key = resolve_key(provider.api_key.expose_secret())
                .with_context(|| format!("cannot configure model '{id}'"))?;
            let _ = entry.client.set(create_adapter(provider));
        }
        Ok(())
    }

    pub fn context_window(&self, id: &str) -> Result<usize> {
        Ok(self.entry(id)?.context_window)
    }

    pub fn display_name(&self, id: &str) -> Result<String> {
        Ok(self.entry(id)?.name.clone())
    }

    pub fn provider_name(&self, id: &str) -> Result<String> {
        self.entry(id)?;
        Ok(id
            .split_once('/')
            .map_or("", |(provider, _)| provider)
            .to_string())
    }

    pub fn protocol(&self, id: &str) -> Result<String> {
        Ok(self.entry(id)?.provider.protocol.to_string())
    }

    pub fn choices(&self, current: &str, recent: &[String]) -> Vec<ModelOption> {
        let mut choices = self
            .entries
            .iter()
            .map(|(id, entry)| ModelOption {
                id: id.clone(),
                name: entry.name.clone(),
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

    fn route(&self, model: &ModelId) -> Result<(&dyn ModelClient, &ModelId), ProtocolError> {
        let entry = self
            .entry(model.as_str())
            .map_err(|error| ProtocolError::InvalidRequest(error.to_string()))?;
        let client = entry.client.get().ok_or_else(|| {
            ProtocolError::InvalidRequest("model connection has not been prepared".into())
        })?;
        Ok((client.as_ref(), &entry.model_id))
    }

    fn route_request(
        &self,
        mut request: ModelRequest,
    ) -> Result<(&dyn ModelClient, ModelRequest), ProtocolError> {
        let (client, model) = self.route(&request.model)?;
        request.model = model.clone();
        Ok((client, request))
    }
}

impl ModelClient for Models {
    fn estimate_request_tokens(&self, request: ModelRequestRef<'_>) -> Option<usize> {
        let (client, model) = self.route(request.model).ok()?;
        client.estimate_request_tokens(ModelRequestRef { model, ..request })
    }

    fn prepare(&self, request: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
        let (client, request) = self.route_request(request)?;
        client.prepare(request)
    }

    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (client, request) = self.route_request(request)?;
        client.stream(request)
    }
}

fn select_model(
    explicit: Option<String>,
    default: Option<String>,
    recent: &[String],
    entries: &BTreeMap<String, Entry>,
) -> Result<String> {
    if let Some(id) = explicit.or(default) {
        anyhow::ensure!(
            entries.contains_key(&id),
            "unknown model '{id}'; use a configured provider/model"
        );
        return Ok(id);
    }
    recent
        .iter()
        .find(|id| entries.contains_key(*id))
        .cloned()
        .or_else(|| entries.keys().next().cloned())
        .context("no models configured")
}

fn resolve_key(value: &str) -> Result<SecretString> {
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

#[cfg(test)]
fn config_path() -> PathBuf {
    ash_core::ash_data_dir().join("ash.yaml")
}

fn read_config(path: &Path) -> Result<Config> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_yaml::from_str(&text)
            .with_context(|| format!("invalid configuration: {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

fn read_recent(path: &Path) -> Result<Vec<String>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("invalid recent models: {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

async fn remember_at(recent: &mut Vec<String>, id: &str, directory: PathBuf) -> Result<()> {
    recent.retain(|item| item != id);
    recent.insert(0, id.to_owned());
    recent.truncate(10);
    let bytes = serde_json::to_vec(recent)?;
    tokio::task::spawn_blocking(move || -> Result<()> {
        use std::io::Write;
        std::fs::create_dir_all(&directory)?;
        let mut file = tempfile::NamedTempFile::new_in(&directory)?;
        file.write_all(&bytes)?;
        file.persist(directory.join("model.json"))?;
        Ok(())
    })
    .await??;
    Ok(())
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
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
    fn configuration_is_complete_without_cli_or_implicit_environment_overrides() {
        let config: Config = serde_yaml::from_str(
            r#"
providers:
  gateway:
    base_url: https://example.test
    api_key: "{env:EXPLICIT_KEY}"
    models:
      coding:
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
        assert_eq!(
            models.display_name("gateway/coding").unwrap(),
            "Coding Display"
        );
        assert_eq!(models.provider_name("gateway/coding").unwrap(), "gateway");
        assert_eq!(entry.context_window, 32000);
        assert_eq!(entry.provider.protocol, Protocol::Responses);
        assert_eq!(
            entry.provider.base_url.as_deref(),
            Some("https://example.test")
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
            models.display_name("p/vendor/model").unwrap(),
            "vendor/model"
        );
        assert_eq!(models.provider_name("p/vendor/model").unwrap(), "p");
        assert_eq!(
            models.choices("p/vendor/model", &[])[0].name,
            "vendor/model"
        );
        assert!(serde_yaml::from_str::<Config>(
            "providers: {p: {models: {m: {protocol: openai, model_id: other}}}}"
        )
        .is_err());
        let empty: Config =
            serde_yaml::from_str("providers: {p: {models: {'': {protocol: openai}}}}").unwrap();
        assert!(Models::from_config(empty).is_err());
    }

    #[test]
    fn global_config_lives_alongside_session_and_history_data() {
        assert_eq!(config_path(), ash_core::ash_data_dir().join("ash.yaml"));
    }

    #[test]
    fn reads_yaml_comments_native_options_and_rejects_typos() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("ash.yaml");
        assert!(read_config(&path).unwrap().providers.is_empty());
        std::fs::write(&path, "model: gateway/coding\nproviders:\n  gateway:\n    api_key: '{env:TEST_KEY}' # resolved only when selected\n    models:\n      coding:\n        protocol: openai-responses\n        name: Coding Display\n        options:\n          reasoning: {effort: high}\n").unwrap();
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
    fn recent_models_preserve_order_and_allow_a_missing_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("model.json");
        assert!(read_recent(&path).unwrap().is_empty());
        std::fs::write(&path, r#"["b/m", "a/m"]"#).unwrap();
        assert_eq!(read_recent(&path).unwrap(), ["b/m", "a/m"]);
    }

    #[test]
    fn recent_models_reject_invalid_data_and_read_failures() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("model.json");
        for data in ["not-json", "", "{}", r#""a/m""#, r#"["a/m", 1]"#] {
            std::fs::write(&path, data).unwrap();
            assert!(read_recent(&path).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), data);
        }
        assert!(read_recent(directory.path()).is_err());
    }

    #[test]
    fn explicit_then_default_then_valid_recent_then_sorted_fallback() {
        let entries = BTreeMap::from([
            ("a/m".into(), entry("m", "test")),
            ("b/m".into(), entry("m", "test")),
        ]);
        let recent = vec!["removed/m".into(), "b/m".into()];
        assert_eq!(
            select_model(Some("a/m".into()), Some("b/m".into()), &recent, &entries).unwrap(),
            "a/m"
        );
        assert_eq!(
            select_model(None, Some("a/m".into()), &recent, &entries).unwrap(),
            "a/m"
        );
        assert_eq!(select_model(None, None, &recent, &entries).unwrap(), "b/m");
        assert_eq!(select_model(None, None, &[], &entries).unwrap(), "a/m");
        assert!(select_model(Some("m".into()), None, &recent, &entries).is_err());
        assert!(select_model(None, Some("missing/m".into()), &recent, &entries).is_err());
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
    fn routing_estimates_borrow_the_original_request() {
        struct Borrowed;
        impl ModelClient for Borrowed {
            fn estimate_request_tokens(&self, request: ModelRequestRef<'_>) -> Option<usize> {
                assert_eq!(request.model.as_str(), "api");
                Some(request.context as *const ash_core::ModelContext as usize)
            }
            fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
                unreachable!()
            }
        }
        let registered = entry("api", "test");
        assert!(registered.client.set(Arc::new(Borrowed)).is_ok());
        let models = Models {
            entries: BTreeMap::from([("provider/api".into(), registered)]),
        };
        let request = ModelRequest {
            model: ModelId::new("provider/api"),
            session_id: None,
            system: Some("prompt".into()),
            context: Default::default(),
            tools: Vec::new(),
            max_tokens: None,
        };
        assert_eq!(
            models.estimate_request_tokens(request.view()),
            Some(&request.context as *const ash_core::ModelContext as usize)
        );
        assert_eq!(request.model.as_str(), "provider/api");
    }

    #[test]
    fn routes_identical_api_ids_to_distinct_clients() {
        struct Capture(std::sync::Mutex<Vec<String>>);
        impl ModelClient for Capture {
            fn estimate_request_tokens(&self, request: ModelRequestRef<'_>) -> Option<usize> {
                assert_eq!(request.model.as_str(), "actual/model");
                Some(123)
            }

            fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
                self.0.lock().unwrap().push(request.model.to_string());
                Ok(Box::pin(futures::stream::empty()))
            }
        }
        let a = Arc::new(Capture(Default::default()));
        let b = Arc::new(Capture(Default::default()));
        let first = entry("actual/model", "test");
        let second = entry("actual/model", "test");
        assert!(first.client.set(a.clone()).is_ok());
        assert!(second.client.set(b.clone()).is_ok());
        let models = Models {
            entries: BTreeMap::from([
                ("a/actual/model".into(), first),
                ("b/actual/model".into(), second),
            ]),
        };
        for id in ["a/actual/model", "b/actual/model", "a/actual/model"] {
            let request = ModelRequest {
                model: ModelId::new(id),
                session_id: None,
                system: None,
                context: Default::default(),
                tools: vec![],
                max_tokens: None,
            };
            assert_eq!(models.estimate_request_tokens(request.view()), Some(123));
            let prepared = ModelClient::prepare(&models, request).unwrap();
            assert_eq!(prepared.estimated_tokens(), Some(123));
            let _stream = prepared.stream().unwrap();
        }
        assert_eq!(*a.0.lock().unwrap(), ["actual/model", "actual/model"]);
        assert_eq!(*b.0.lock().unwrap(), ["actual/model"]);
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
