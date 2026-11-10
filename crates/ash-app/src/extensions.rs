//! App-owned resources implement the small execution preparation protocol.
use crate::AppConfig;
use ash_agent::{McpManager, Skill};
use ash_core::{
    AshError, ContextUpdate, Extension, PrepareBoundary, PrepareContext, PrepareOutput,
    ToolContribution, ToolPolicy,
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};
use tokio::sync::Mutex;

type Snapshots = Mutex<BTreeMap<PathBuf, (u64, PrepareOutput)>>;

pub(crate) struct Skills {
    config: Arc<AppConfig>,
    revision: AtomicU64,
    snapshots: Snapshots,
}
impl Skills {
    pub fn new(config: Arc<AppConfig>) -> Self {
        Self {
            config,
            revision: AtomicU64::new(0),
            snapshots: Mutex::default(),
        }
    }
    pub fn refresh(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
    }
}
#[async_trait::async_trait]
impl Extension for Skills {
    fn id(&self) -> &str {
        "skills"
    }
    async fn prepare(&self, context: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        let revision = self.revision.load(Ordering::Acquire);
        let mut snapshots = self.snapshots.lock().await;
        if !matches!(context.boundary, PrepareBoundary::Start) {
            if let Some((cached_revision, output)) = snapshots.get(context.working_directory) {
                if *cached_revision == revision {
                    return Ok(output.clone());
                }
            }
        }
        let config = self.config.clone();
        let directory = context.working_directory.to_path_buf();
        let starting = matches!(context.boundary, PrepareBoundary::Start);
        let output = tokio::task::spawn_blocking(move || {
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
        .map_err(|error| AshError::Config(error.into()))??;
        snapshots.insert(
            context.working_directory.to_path_buf(),
            (revision, output.clone()),
        );
        Ok(output)
    }
}

pub(crate) struct Mcp {
    config: Arc<AppConfig>,
    resources: crate::project::McpResources,
    revision: AtomicU64,
    snapshots: Snapshots,
}
impl Mcp {
    pub fn new(config: Arc<AppConfig>) -> Self {
        Self {
            config,
            resources: Default::default(),
            revision: AtomicU64::new(0),
            snapshots: Mutex::default(),
        }
    }
    pub fn refresh(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
    }
    pub async fn close(&self) {
        self.snapshots.lock().await.clear();
        self.resources.clear().await;
    }
}
#[async_trait::async_trait]
impl Extension for Mcp {
    fn id(&self) -> &str {
        "mcp"
    }
    async fn prepare(&self, context: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        let revision = self.revision.load(Ordering::Acquire);
        let mut snapshots = self.snapshots.lock().await;
        if !matches!(context.boundary, PrepareBoundary::Start) {
            if let Some((cached_revision, output)) = snapshots.get(context.working_directory) {
                if *cached_revision == revision {
                    return Ok(output.clone());
                }
            }
        }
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
        let output = PrepareOutput {
            sections: vec![ContextUpdate::McpCatalog {
                servers: manager.catalog(),
            }],
            tools: Some(ToolContribution {
                tools: manager.discover_tools(),
                policy: ToolPolicy::Mcp,
            }),
        };
        snapshots.insert(
            context.working_directory.to_path_buf(),
            (revision, output.clone()),
        );
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context<'a>(
        directory: &'a std::path::Path,
        cancellation: &'a ash_core::CancellationToken,
        boundary: PrepareBoundary,
    ) -> PrepareContext<'a> {
        PrepareContext {
            session_id: ash_core::SessionId::new(),
            message_id: ash_core::MessageId::new(),
            working_directory: directory,
            cancellation,
            boundary,
        }
    }

    fn has_fixture(output: &PrepareOutput) -> bool {
        output.sections.iter().any(|section| {
            matches!(
                section,
                ContextUpdate::SkillCatalog { entries }
                    if entries.iter().any(|entry| entry.name == "prompt-context-fixture")
            )
        })
    }

    #[tokio::test]
    async fn skill_snapshots_are_directory_local_and_refresh_observes_disabled_skills() {
        let data = tempfile::tempdir().unwrap();
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let skill_directory = first.path().join(".agents/skills/prompt-context-fixture");
        std::fs::create_dir_all(&skill_directory).unwrap();
        std::fs::write(
            skill_directory.join("SKILL.md"),
            "---\nname: prompt-context-fixture\ndescription: fixture skill\n---\nfixture instructions",
        )
        .unwrap();
        let skills = Skills::new(Arc::new(AppConfig {
            data_dir: data.path().to_path_buf(),
            ..AppConfig::default()
        }));
        let cancellation = ash_core::CancellationToken::new();
        let first_context = context(first.path(), &cancellation, PrepareBoundary::Start);
        assert!(has_fixture(&skills.prepare(&first_context).await.unwrap()));
        let second_context = context(second.path(), &cancellation, PrepareBoundary::Start);
        assert!(!has_fixture(
            &skills.prepare(&second_context).await.unwrap()
        ));
        std::fs::write(
            data.path().join("extensions.json"),
            r#"{"disabled_skills":["prompt-context-fixture"]}"#,
        )
        .unwrap();
        let next_context = context(first.path(), &cancellation, PrepareBoundary::ModelRequest);
        assert!(has_fixture(&skills.prepare(&next_context).await.unwrap()));
        skills.refresh();
        assert!(!has_fixture(&skills.prepare(&next_context).await.unwrap()));
    }

    #[tokio::test]
    async fn mcp_returns_its_snapshot_until_refresh_and_keeps_the_mcp_policy() {
        let data = tempfile::tempdir().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let mcp = Mcp::new(Arc::new(AppConfig {
            data_dir: data.path().to_path_buf(),
            ..AppConfig::default()
        }));
        let cancellation = ash_core::CancellationToken::new();
        let start = context(directory.path(), &cancellation, PrepareBoundary::Start);
        let initial = mcp.prepare(&start).await.unwrap();
        assert_eq!(initial.tools.unwrap().policy, ToolPolicy::Mcp);
        std::fs::write(data.path().join("extensions.json"), "invalid json").unwrap();
        let next = context(
            directory.path(),
            &cancellation,
            PrepareBoundary::ModelRequest,
        );
        let cached = mcp.prepare(&next).await.unwrap();
        assert!(matches!(
            cached.sections.as_slice(),
            [ContextUpdate::McpCatalog { servers }] if servers.is_empty()
        ));
        mcp.refresh();
        assert!(mcp.prepare(&next).await.is_err());
        std::fs::write(data.path().join("extensions.json"), "{}").unwrap();
        assert!(mcp.prepare(&next).await.is_ok());
        mcp.close().await;
    }
}
