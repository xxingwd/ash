use std::{collections::BTreeSet, path::Path};

use anyhow::{Context, Result};
use ash_agent::McpServerConfig;
use ash_core::AshError;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};

use crate::{models, persistence::replace_file, App, ModelConfiguration, Models};

#[derive(Clone, Serialize, Deserialize)]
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
            anyhow::ensure!(
                !server.config.name.is_empty()
                    && server
                        .config
                        .name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')),
                "MCP 名称只能包含字母、数字、下划线和连字符"
            );
            anyhow::ensure!(names.insert(&server.config.name), "MCP 名称不能重复");
            anyhow::ensure!(
                !server.config.command.trim().is_empty(),
                "MCP 启动命令不能为空"
            );
        }
        Ok(())
    }
}

impl App {
    pub async fn model_configuration(&self) -> Result<ModelConfiguration> {
        let path = self.data_directory().join("model.yaml");
        tokio::task::spawn_blocking(move || models::read_config(&path)).await?
    }

    /// Preserve unchanged credentials; validate before atomically replacing model.yaml.
    pub async fn save_model_configuration(&self, config: ModelConfiguration) -> Result<()> {
        self.replace_models(config).await.map_err(Into::into)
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
            .context("请填写 API 密钥")?;
        Ok(models::resolve_key(value)?.expose_secret().to_owned())
    }

    pub async fn extension_configuration(&self) -> Result<ExtensionConfiguration> {
        let path = self.data_directory().join("extensions.json");
        tokio::task::spawn_blocking(move || read_extensions(&path))
            .await?
            .map_err(Into::into)
    }

    pub async fn save_extension_configuration(&self, config: ExtensionConfiguration) -> Result<()> {
        let path = self.data_directory().join("extensions.json");
        let (skills, mcp) = tokio::task::spawn_blocking(move || {
            config.validate()?;
            let previous = read_extensions(&path)?;
            let skills = previous.disabled_skills != config.disabled_skills;
            let mcp = serde_json::to_value(&previous.mcp_servers)?
                != serde_json::to_value(&config.mcp_servers)?;
            replace_file(&path, &serde_json::to_vec_pretty(&config)?)?;
            Ok::<_, anyhow::Error>((skills, mcp))
        })
        .await??;
        self.call(false, 0, |reply| {
            crate::runtime::Command::RefreshExtensions { skills, mcp, reply }
        })
        .await?;
        Ok(())
    }
}

pub(crate) fn write_models(path: &Path, mut config: ModelConfiguration) -> Result<Models> {
    let previous = models::read_config(path)?;
    for (id, provider) in &mut config.providers {
        if provider.api_key.is_none() {
            provider.api_key = previous.providers.get(id).and_then(|p| p.api_key.clone());
        }
    }
    let models = Models::from_config(config.clone())?;
    replace_file(path, serde_yaml::to_string(&config)?.as_bytes())?;
    Ok(models)
}

pub(crate) fn read_extensions(path: &Path) -> Result<ExtensionConfiguration, AshError> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let config: ExtensionConfiguration = serde_json::from_slice(&bytes)
                .map_err(|error| AshError::Config(error.to_string()))?;
            config
                .validate()
                .map_err(|error| AshError::Config(error.to_string()))?;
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
