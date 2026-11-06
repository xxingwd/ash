//! App-owned resources implement the small execution preparation protocol.
use crate::AppConfig;
use ash_agent::{McpManager, Skill};
use ash_core::{
    AshError, Extension, ExtensionKind, PrepareBoundary, PrepareContext, PrepareOutput,
};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

pub(crate) struct Skills {
    config: Arc<AppConfig>,
    revision: AtomicU64,
}
impl Skills {
    pub fn new(config: Arc<AppConfig>) -> Self {
        Self {
            config,
            revision: AtomicU64::new(0),
        }
    }
    pub fn refresh(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
    }
}
#[async_trait::async_trait]
impl Extension for Skills {
    fn kind(&self) -> ExtensionKind {
        ExtensionKind::Skills
    }
    fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
    async fn prepare(&self, context: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        let config = self.config.clone();
        let directory = context.working_directory.to_path_buf();
        let starting = matches!(context.boundary, PrepareBoundary::Start);
        tokio::task::spawn_blocking(move || {
            let settings =
                crate::settings::read_extensions(&config.data_dir.join("extensions.json"))?;
            let skills = Skill::discover(&directory)?
                .into_iter()
                .filter(|skill| !settings.disabled_skills.contains(&skill.name))
                .collect::<Vec<_>>();
            let selected = config
                .skill
                .as_ref()
                .filter(|name| skills.iter().any(|skill| &skill.name == *name));
            if starting && config.skill.is_some() && selected.is_none() {
                return Err(AshError::Config(
                    format!(
                        "skill not found: {}",
                        config.skill.as_deref().unwrap_or_default()
                    )
                    .into(),
                ));
            }
            Skill::prepare(skills, selected.map(String::as_str)).map_err(Into::into)
        })
        .await
        .map_err(|error| AshError::Config(error.into()))?
    }
}

pub(crate) struct Mcp {
    config: Arc<AppConfig>,
    resources: crate::project::McpResources,
    revision: AtomicU64,
}
impl Mcp {
    pub fn new(config: Arc<AppConfig>) -> Self {
        Self {
            config,
            resources: Default::default(),
            revision: AtomicU64::new(0),
        }
    }
    pub fn refresh(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
    }
    pub async fn close(&self) {
        self.resources.clear().await;
    }
}
#[async_trait::async_trait]
impl Extension for Mcp {
    fn kind(&self) -> ExtensionKind {
        ExtensionKind::Mcp
    }
    fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
    async fn prepare(&self, context: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        let path = self.config.data_dir.join("extensions.json");
        let settings = tokio::task::spawn_blocking(move || crate::settings::read_extensions(&path))
            .await
            .map_err(|error| AshError::Config(error.into()))??;
        let servers = settings
            .mcp_servers
            .into_iter()
            .filter(|server| server.enabled)
            .map(|server| server.config)
            .collect();
        let manager: Arc<McpManager> = self
            .resources
            .get(context.working_directory, servers)
            .await?;
        let tools = manager.discover_tools();
        Ok(PrepareOutput::Mcp {
            servers: manager.catalog(),
            tools: Some(tools),
        })
    }
}
