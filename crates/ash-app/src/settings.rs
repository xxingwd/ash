use std::{collections::BTreeSet, path::Path};

use crate::storage::Result;
use anyhow::Context;
use ash_agent::McpServerConfig;
use ash_core::{AppError, AshError};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};

use crate::{
    models,
    persistence::{replace_file, Replaced},
    App, ModelConfiguration, Models,
};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpExtension {
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(flatten)]
    pub config: McpServerConfig,
}

const fn enabled() -> bool {
    true
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionConfiguration {
    #[serde(default)]
    pub mcp_servers: Vec<McpExtension>,
    #[serde(default)]
    pub disabled_skills: BTreeSet<String>,
}

impl ExtensionConfiguration {
    fn validate(&self) -> Result<()> {
        let mut names = BTreeSet::new();
        for server in &self.mcp_servers {
            server.config.validate()?;
            if !names.insert(&server.config.name) {
                return Err(AshError::Config("MCP 名称不能重复".into()));
            }
        }
        Ok(())
    }
}

impl App {
    pub async fn model_configuration(&self) -> Result<ModelConfiguration> {
        let path = self.data_directory().join("model.yaml");
        tokio::task::spawn_blocking(move || models::read_config(&path))
            .await
            .map_err(|error| AshError::Config(error.into()))?
            .map_err(|error| AshError::Config(error.into()))
    }

    /// Preserve unchanged credentials; validate before atomically replacing model.yaml.
    pub async fn save_model_configuration(&self, config: ModelConfiguration) -> Result<()> {
        self.replace_models(config).await
    }

    /// Resolve an explicitly supplied key or the saved provider key, including env references.
    pub async fn provider_key(&self, provider: &str, supplied: Option<&str>) -> Result<String> {
        let config = self.model_configuration().await?;
        let value = supplied
            .or_else(|| {
                config
                    .providers
                    .get(provider)
                    .and_then(|provider| provider.api_key.as_deref())
            })
            .context("请填写 API 密钥")
            .map_err(|error| AshError::Config(error.into()))?;
        Ok(models::resolve_key(value)
            .map_err(|error| AshError::Config(error.into()))?
            .expose_secret()
            .to_owned())
    }

    pub async fn extension_configuration(&self) -> Result<ExtensionConfiguration> {
        let path = self.data_directory().join("extensions.json");
        tokio::task::spawn_blocking(move || read_extensions(&path))
            .await
            .map_err(|error| AshError::Config(error.into()))?
    }

    pub async fn save_extension_configuration(&self, config: ExtensionConfiguration) -> Result<()> {
        self.ensure_open()?;
        let weight = serde_json::to_vec(&config)
            .map_err(|error| AshError::Config(error.into()))?
            .len();
        let permit = self.write_budget(weight)?;
        let resources = self.resources.clone();
        let save = resources.extension_settings.clone().lock_owned().await;
        self.ensure_open()?;
        if *save {
            return Err(AppError::StorageUnavailable.into());
        }
        self.executor
            .spawn(async move {
                let _save = save;
                let _permit = permit;
                let path = resources.config.data_dir.join("extensions.json");
                let replacement =
                    tokio::task::spawn_blocking(move || write_extensions(&path, config))
                        .await
                        .map_err(|error| AshError::Config(error.into()))??;
                let (skills, mcp) = replacement.value;
                if skills {
                    resources.refresh(crate::plugin::Refresh::Skills);
                }
                if mcp {
                    resources.refresh(crate::plugin::Refresh::Mcp);
                }
                replacement.durability.map_err(Into::into)
            })
            .await
            .map_err(|error| AshError::Config(error.into()))?
    }
}

pub(crate) fn write_extensions(
    path: &Path,
    config: ExtensionConfiguration,
) -> Result<Replaced<(bool, bool)>> {
    config.validate()?;
    let previous = read_extensions(path)?;
    let skills = previous.disabled_skills != config.disabled_skills;
    let mcp = previous.mcp_servers != config.mcp_servers;
    let bytes =
        serde_json::to_vec_pretty(&config).map_err(|error| AshError::Config(error.into()))?;
    replace_file(path, &bytes, (skills, mcp)).map_err(|error| AshError::Config(error.into()))
}

pub(crate) fn write_models(
    path: &Path,
    mut config: ModelConfiguration,
) -> anyhow::Result<Replaced<Models>> {
    let previous = models::read_config(path)?;
    for (id, provider) in &mut config.providers {
        if provider.api_key.is_none() {
            provider.api_key = previous.providers.get(id).and_then(|p| p.api_key.clone());
        }
    }
    let bytes = serde_yaml::to_string(&config)?;
    let models = Models::from_config(config)?;
    models.select(None, None)?;
    replace_file(path, bytes.as_bytes(), models)
}

pub(crate) fn read_extensions(path: &Path) -> Result<ExtensionConfiguration> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let config: ExtensionConfiguration =
                serde_json::from_slice(&bytes).map_err(|error| AshError::Config(error.into()))?;
            config.validate()?;
            Ok(config)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_parse_errors_preserve_their_typed_source() {
        use std::error::Error;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("extensions.json");
        std::fs::write(&path, "{").unwrap();
        let error = read_extensions(&path).err().unwrap();
        assert!(error.source().unwrap().is::<serde_json::Error>());
    }

    #[test]
    fn extension_configuration_preserves_the_common_mcp_server_shape() {
        let config: ExtensionConfiguration = serde_json::from_str(r#"{"mcp_servers":[{"name":"test","command":"npx","args":["-y","server"],"env":{"TOKEN":"fixture"}}],"disabled_skills":["fixture"]}"#).unwrap();
        insta::assert_json_snapshot!(config, @r#"
        {
          "mcp_servers": [
            {
              "enabled": true,
              "name": "test",
              "command": "npx",
              "args": [
                "-y",
                "server"
              ],
              "env": {
                "TOKEN": "fixture"
              }
            }
          ],
          "disabled_skills": [
            "fixture"
          ]
        }
        "#);
    }

    #[test]
    fn missing_extension_file_has_no_effect_on_existing_installations() {
        let directory = tempfile::tempdir().unwrap();
        let config = read_extensions(&directory.path().join("extensions.json")).unwrap();
        assert!(config.mcp_servers.is_empty() && config.disabled_skills.is_empty());
    }

    #[test]
    fn duplicate_servers_and_empty_commands_are_rejected() {
        let server = McpExtension {
            enabled: true,
            config: McpServerConfig {
                name: "test".into(),
                command: "tool".into(),
                args: vec![],
                env: None,
            },
        };
        let duplicate = ExtensionConfiguration {
            mcp_servers: vec![server.clone(), server],
            ..Default::default()
        };
        assert!(duplicate.validate().is_err());
        let empty: ExtensionConfiguration = serde_json::from_str(
            r#"{"mcp_servers":[{"name":"a","command":"","args":[],"env":null}]}"#,
        )
        .unwrap();
        assert!(empty.validate().is_err());
    }
}
