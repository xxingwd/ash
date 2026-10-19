use crate::{AppConfig, ExtensionConfiguration, Session};
use anyhow::{Context, Result};
use ash_agent::{install_skills, Agent, PromptContext, Skill};
use ash_core::AshError;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub fn canonical_working_dir(directory: PathBuf) -> Result<PathBuf> {
    let resolved = directory
        .canonicalize()
        .with_context(|| format!("cannot resolve {}", directory.display()))?;
    anyhow::ensure!(
        resolved.is_dir(),
        "project is not a directory: {}",
        resolved.display()
    );
    Ok(resolved)
}
pub(crate) struct Environment {
    pub base: Agent,
    selected: Option<Skill>,
}
pub(crate) async fn environment(
    directory: PathBuf,
    options: Arc<AppConfig>,
    extensions: ExtensionConfiguration,
) -> Result<Environment, AshError> {
    let servers = extensions
        .mcp_servers
        .iter()
        .filter(|s| s.enabled)
        .map(|s| s.config.clone())
        .collect::<Vec<_>>();
    let mut mcp = ash_agent::McpManager::new();
    for server in servers {
        mcp.connect(server).await?;
    }
    let mut extra = Vec::new();
    extra.extend(mcp.discover_tools().await);
    tokio::task::spawn_blocking(move || {
        let mut tools = ash_tools::tools(directory.clone())?;
        tools.extend(extra);
        let skills = Skill::discover(&directory)?
            .into_iter()
            .filter(|s| !extensions.disabled_skills.contains(&s.name))
            .collect::<Vec<_>>();
        let selected = options
            .skill
            .as_ref()
            .map(|name| {
                skills
                    .iter()
                    .find(|s| &s.name == name)
                    .cloned()
                    .ok_or_else(|| AshError::Config(format!("skill not found: {name}")))
            })
            .transpose()?;
        let base = Agent::new(ash_core::ModelId::new("unconfigured"), tools)
            .with_prompt_context(PromptContext::load(&directory)?);
        let base = install_skills(base, skills, selected.as_ref())?;
        Ok(Environment { base, selected })
    })
    .await
    .map_err(|e| AshError::Config(e.to_string()))?
}
pub(crate) fn configure(
    environment: &Environment,
    session: &Session,
    limit: usize,
) -> Result<Agent, AshError> {
    let mut agent = environment
        .base
        .clone()
        .configure(&session.config)?
        .with_max_context_tokens(limit);
    if let Some(skill) = &environment.selected {
        agent = skill.activate_tools(agent)?;
    }
    Ok(agent)
}

pub(crate) fn read_extensions(directory: &Path) -> Result<ExtensionConfiguration, AshError> {
    match std::fs::read(directory.join("extensions.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| AshError::Config(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ExtensionConfiguration::default()),
        Err(e) => Err(e.into()),
    }
}
