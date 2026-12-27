//! App-owned resources implement the small execution preparation protocol.
use crate::{
    project::{McpResources, SelectedMcp},
    AppConfig,
};
use ash_agent::{Profile, Skill};
use ash_core::{AshError, Extension, PrepareBoundary, PrepareContext, PrepareOutput};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};
use tokio::sync::Mutex;

#[derive(Default)]
pub struct Workspace {
    sources: Option<(Arc<Skills>, Arc<Mcp>)>,
}

#[async_trait::async_trait]
impl crate::plugin::Plugin for Workspace {
    fn name(&self) -> &'static str {
        "workspace"
    }

    fn setup(&mut self, ctx: &mut crate::plugin::Context<'_>) -> Result<(), AshError> {
        let config = Arc::new(ctx.config.clone());
        let skills = Arc::new(Skills::new(config.clone()));
        let mcp = Arc::new(Mcp::new(config));
        self.sources = Some((skills.clone(), mcp.clone()));
        ctx.sources
            .refresh
            .push(Box::new(move |change| match change {
                crate::plugin::Refresh::Skills => skills.refresh(),
                crate::plugin::Refresh::Mcp => mcp.refresh(),
            }));
        Ok(())
    }

    async fn prepare(&self, ctx: &mut crate::plugin::Execution<'_>) -> Result<(), AshError> {
        let (skills, mcp) = self
            .sources
            .as_ref()
            .ok_or_else(|| AshError::Config("workspace not initialized".into()))?;
        let directory = ctx.working_directory()?.to_owned();
        let files = tokio::task::spawn_blocking(move || ash_tools::file_tools(directory))
            .await
            .map_err(|error| AshError::Config(error.into()))??;
        ctx.tools.extend(files);
        ctx.extension(Arc::new(ash_agent::Instructions::workspace()));
        ctx.extension(Arc::new(skills.with_profile(ctx.profile)));
        ctx.extension(Arc::new(mcp.with_profile(ctx.profile)));
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), AshError> {
        if let Some((_, mcp)) = &self.sources {
            mcp.close().await;
        }
        Ok(())
    }
}

pub struct WebFetch;

impl crate::plugin::Plugin for WebFetch {
    fn name(&self) -> &'static str {
        "webfetch"
    }

    fn setup(&mut self, ctx: &mut crate::plugin::Context<'_>) -> Result<(), AshError> {
        ctx.tool(ash_tools::webfetch()?);
        Ok(())
    }
}

type Snapshots = Mutex<BTreeMap<PathBuf, (u64, PrepareOutput)>>;

pub(crate) struct Skills {
    config: Arc<AppConfig>,
    revision: Arc<AtomicU64>,
    names: Option<Vec<String>>,
    snapshots: Snapshots,
}
impl Skills {
    pub fn new(config: Arc<AppConfig>) -> Self {
        Self {
            config,
            revision: Arc::new(AtomicU64::new(0)),
            names: None,
            snapshots: Mutex::default(),
        }
    }
    pub fn with_profile(&self, profile: Option<&Profile>) -> Self {
        Self {
            config: self.config.clone(),
            revision: self.revision.clone(),
            names: profile.and_then(Profile::skills).map(<[String]>::to_vec),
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
    fn revalidate_before_tools(&self) -> bool {
        true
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
        let names = self.names.clone();
        let output = tokio::task::spawn_blocking(move || {
            let settings =
                crate::settings::read_extensions(&config.data_dir.join("extensions.json"))?;
            let skills = Skill::discover(&directory)?
                .into_iter()
                .filter(|skill| !settings.disabled_skills.contains(&skill.name))
                .collect::<Vec<_>>();
            let skills = select(
                skills,
                names.as_deref(),
                |skill| skill.name.as_str(),
                "skills",
                starting,
            )?;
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

struct McpSnapshot {
    revision: u64,
    selected: Arc<SelectedMcp>,
}

pub(crate) struct Mcp {
    config: Arc<AppConfig>,
    resources: Arc<McpResources>,
    revision: Arc<AtomicU64>,
    names: Option<Vec<String>>,
    snapshots: Mutex<BTreeMap<PathBuf, McpSnapshot>>,
}
impl Mcp {
    pub fn new(config: Arc<AppConfig>) -> Self {
        Self {
            config,
            resources: Default::default(),
            revision: Arc::new(AtomicU64::new(0)),
            names: None,
            snapshots: Mutex::default(),
        }
    }
    pub fn with_profile(&self, profile: Option<&Profile>) -> Self {
        Self {
            config: self.config.clone(),
            resources: self.resources.clone(),
            revision: self.revision.clone(),
            names: profile
                .and_then(Profile::mcp_servers)
                .map(<[String]>::to_vec),
            snapshots: Mutex::default(),
        }
    }
    pub fn refresh(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.resources.prune();
    }
    pub async fn close(&self) {
        self.snapshots.lock().await.clear();
        self.resources.clear().await;
    }
}
impl Drop for Mcp {
    fn drop(&mut self) {
        self.snapshots.get_mut().clear();
        self.resources.prune();
    }
}
#[async_trait::async_trait]
impl Extension for Mcp {
    fn id(&self) -> &str {
        "mcp"
    }
    fn revalidate_before_tools(&self) -> bool {
        true
    }

    async fn prepare(&self, context: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        let revision = self.revision.load(Ordering::Acquire);
        let mut snapshots = self.snapshots.lock().await;
        if !matches!(context.boundary, PrepareBoundary::Start) {
            if let Some(snapshot) = snapshots.get(context.working_directory) {
                if snapshot.revision == revision {
                    return Ok(snapshot.selected.output.clone());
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
        let servers = select(
            servers,
            self.names.as_deref(),
            |server: &ash_agent::McpServerConfig| server.name.as_str(),
            "MCP servers",
            matches!(context.boundary, PrepareBoundary::Start),
        )?;
        let selected = self
            .resources
            .get(context.working_directory, servers)
            .await?;
        let output = selected.output.clone();
        snapshots.insert(
            context.working_directory.to_path_buf(),
            McpSnapshot { revision, selected },
        );
        self.resources.prune();
        Ok(output)
    }
}

// Validate explicit names at execution start; refreshes may revoke resources.
fn select<T>(
    available: Vec<T>,
    names: Option<&[String]>,
    name: impl Fn(&T) -> &str,
    kind: &str,
    starting: bool,
) -> Result<Vec<T>, AshError> {
    let Some(names) = names else {
        return Ok(available);
    };
    if starting {
        let missing = names
            .iter()
            .filter(|wanted| !available.iter().any(|item| name(item) == wanted.as_str()))
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            return Err(AshError::Config(
                format!("profile references unavailable {kind}: {missing:?}").into(),
            ));
        }
    }
    Ok(available
        .into_iter()
        .filter(|item| names.iter().any(|wanted| wanted == name(item)))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ContextUpdate, ToolPolicy};

    fn context<'a>(
        directory: &'a std::path::Path,
        cancellation: &'a ash_core::CancellationToken,
        boundary: PrepareBoundary,
    ) -> PrepareContext<'a> {
        PrepareContext {
            session_id: ash_core::SessionId::new(),
            turn_id: ash_core::TurnId::new(),
            working_directory: directory,
            cancellation,
            boundary,
        }
    }

    fn profile(fields: &str) -> Profile {
        Profile::parse(
            "test",
            &format!("---\ndescription: test\n{fields}\n---\nTest"),
        )
        .unwrap()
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

    fn skill_catalog(output: &PrepareOutput) -> &[ash_core::SkillEntry] {
        output
            .sections
            .iter()
            .find_map(|section| match section {
                ContextUpdate::SkillCatalog { entries } => Some(entries.as_slice()),
                _ => None,
            })
            .unwrap()
    }

    fn active_skill(output: &PrepareOutput) -> Option<&ash_core::ActiveSkill> {
        output
            .sections
            .iter()
            .find_map(|section| match section {
                ContextUpdate::ActiveSkill { skill } => Some(skill.as_ref()),
                _ => None,
            })
            .unwrap()
    }

    fn mcp_servers(output: &PrepareOutput) -> &[ash_core::McpServerListing] {
        output
            .sections
            .iter()
            .find_map(|section| match section {
                ContextUpdate::McpCatalog { servers } => Some(servers.as_slice()),
                _ => None,
            })
            .unwrap()
    }

    async fn prepare(
        extension: &impl Extension,
        directory: &std::path::Path,
    ) -> Result<PrepareOutput, AshError> {
        extension
            .prepare(&PrepareContext {
                session_id: ash_core::SessionId::new(),
                turn_id: ash_core::TurnId::new(),
                working_directory: directory,
                cancellation: &ash_core::CancellationToken::new(),
                boundary: PrepareBoundary::Start,
            })
            .await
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
    async fn profiles_select_skills_without_changing_shared_resources() {
        let directory = tempfile::tempdir().unwrap();
        for name in ["first", "second"] {
            let path = directory.path().join(".agents/skills").join(name);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(
                path.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: Test skill\n---\nSkill body"),
            )
            .unwrap();
        }
        let resources = Skills::new(Arc::new(AppConfig {
            data_dir: directory.path().into(),
            ..Default::default()
        }));
        for name in ["first", "second", "first"] {
            let selected = resources.with_profile(Some(&profile(&format!("skills: [{name}]"))));
            let output = prepare(&selected, directory.path()).await.unwrap();
            assert_eq!(
                skill_catalog(&output)
                    .iter()
                    .map(|skill| skill.name.as_str())
                    .collect::<Vec<_>>(),
                [name]
            );
            assert!(active_skill(&output).is_none());
        }
        let output = prepare(&resources, directory.path()).await.unwrap();
        assert!(skill_catalog(&output)
            .iter()
            .any(|skill| skill.name == "first"));
        assert!(skill_catalog(&output)
            .iter()
            .any(|skill| skill.name == "second"));
    }

    #[tokio::test]
    async fn empty_skill_selection_excludes_installed_skills() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(".agents/skills/demo");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("SKILL.md"),
            "---\nname: demo\ndescription: Demo\n---\nSkill body",
        )
        .unwrap();
        let resources = Skills::new(Arc::new(AppConfig {
            data_dir: directory.path().into(),
            ..Default::default()
        }));
        let selected = resources.with_profile(Some(&profile("skills: []")));
        let output = prepare(&selected, directory.path()).await.unwrap();
        assert!(skill_catalog(&output).is_empty());
        assert!(active_skill(&output).is_none());
        assert!(output.tools.unwrap().tools.is_empty());
    }

    #[tokio::test]
    async fn explicit_missing_skills_fail_before_execution() {
        let directory = tempfile::tempdir().unwrap();
        let resources = Skills::new(Arc::new(AppConfig {
            data_dir: directory.path().into(),
            ..Default::default()
        }));
        let selected = resources.with_profile(Some(&profile("skills: [unavailable-test-skill]")));
        let error = prepare(&selected, directory.path()).await.err().unwrap();
        assert!(error.to_string().contains("unavailable-test-skill"));
    }

    #[tokio::test]
    async fn configured_skill_starts_within_the_profile_catalog() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(".agents/skills/demo");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("SKILL.md"),
            "---\nname: demo\ndescription: Demo\n---\nSkill body",
        )
        .unwrap();
        let resources = Skills::new(Arc::new(AppConfig {
            data_dir: directory.path().into(),
            skill: Some("demo".into()),
            ..Default::default()
        }));
        let output = prepare(&resources, directory.path()).await.unwrap();
        assert_eq!(active_skill(&output).unwrap().name, "demo");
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

    #[cfg(unix)]
    struct McpFixture {
        directory: tempfile::TempDir,
        resources: Mcp,
    }

    #[cfg(unix)]
    impl McpFixture {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let resources = Mcp::new(Arc::new(AppConfig {
                data_dir: directory.path().into(),
                ..Default::default()
            }));
            let fixture = Self {
                directory,
                resources,
            };
            fixture.configure(Some("initial"));
            fixture
        }

        fn configure(&self, token: Option<&str>) {
            // A real stdio server with one tool, counting every process start.
            let script = r#"
                printf '%s\n' "$$" >> "$1"
                while IFS= read -r request; do
                    id=$(printf '%s' "$request" | sed -n 's/.*"id":\([^,}]*\).*/\1/p')
                    case "$request" in
                        *'"method":"initialize"'*)
                            result='{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}' ;;
                        *'"method":"tools/list"'*)
                            result='{"tools":[{"name":"echo","description":"Fixture tool","inputSchema":{"type":"object"}}]}' ;;
                        *) continue ;;
                    esac
                    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
                done
            "#;
            let servers = token
                .map(|token| {
                    vec![serde_json::json!({
                        "name": "fixture",
                        "command": "sh",
                        "args": ["-c", script, "ash-mcp-fixture", self.directory.path().join("starts")],
                        "env": {"TOKEN": token}
                    })]
                })
                .unwrap_or_default();
            std::fs::write(
                self.directory.path().join("extensions.json"),
                serde_json::json!({"mcp_servers": servers}).to_string(),
            )
            .unwrap();
        }

        fn starts(&self) -> usize {
            std::fs::read_to_string(self.directory.path().join("starts"))
                .unwrap()
                .lines()
                .count()
        }

        async fn snapshot(&self, scope: &Mcp) -> std::sync::Weak<SelectedMcp> {
            Arc::downgrade(&scope.snapshots.lock().await[self.directory.path()].selected)
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn active_mcp_scopes_share_selected_snapshots_across_unchanged_refreshes() {
        let fixture = McpFixture::new();
        let first = fixture.resources.with_profile(None);
        let second = fixture
            .resources
            .with_profile(Some(&profile("mcp_servers: [fixture]")));
        let directory = fixture.directory.path();
        let (first_output, second_output) =
            tokio::join!(prepare(&first, directory), prepare(&second, directory));
        let first_output = first_output.unwrap();
        let second_output = second_output.unwrap();
        for output in [&first_output, &second_output] {
            assert_eq!(mcp_servers(output)[0].tools.len(), 1);
            assert_eq!(output.tools.as_ref().unwrap().tools.len(), 1);
        }
        let tool = &first_output.tools.as_ref().unwrap().tools[0];
        assert!(Arc::ptr_eq(
            tool,
            &second_output.tools.as_ref().unwrap().tools[0]
        ));
        let original = fixture.snapshot(&first).await;
        fixture.resources.refresh();
        let cancellation = ash_core::CancellationToken::new();
        let next = context(directory, &cancellation, PrepareBoundary::ModelRequest);
        // Refresh and Start still reread settings, but identical selection reuses adapters.
        for output in [
            first.prepare(&next).await.unwrap(),
            second.prepare(&next).await.unwrap(),
            prepare(&first, directory).await.unwrap(),
        ] {
            assert!(Arc::ptr_eq(tool, &output.tools.unwrap().tools[0]));
        }
        assert!(original.ptr_eq(&fixture.snapshot(&second).await));
        assert_eq!(fixture.starts(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn changed_mcp_configuration_isolated_until_each_scope_refreshes() {
        let fixture = McpFixture::new();
        let first = fixture.resources.with_profile(None);
        let second = fixture.resources.with_profile(None);
        let directory = fixture.directory.path();
        prepare(&first, directory).await.unwrap();
        prepare(&second, directory).await.unwrap();
        let original = fixture.snapshot(&first).await;
        fixture.configure(Some("replacement"));
        fixture.resources.refresh();
        let cancellation = ash_core::CancellationToken::new();
        let next = context(directory, &cancellation, PrepareBoundary::ModelRequest);
        first.prepare(&next).await.unwrap();
        let replacement = fixture.snapshot(&first).await;
        assert!(!original.ptr_eq(&replacement));
        assert!(original.upgrade().is_some());
        second.prepare(&next).await.unwrap();
        assert!(original.upgrade().is_none());
        assert!(replacement.ptr_eq(&fixture.snapshot(&second).await));
        assert_eq!(fixture.starts(), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn revoked_mcp_configuration_releases_its_snapshot() {
        let fixture = McpFixture::new();
        let scope = fixture.resources.with_profile(None);
        let directory = fixture.directory.path();
        prepare(&scope, directory).await.unwrap();
        let snapshot = fixture.snapshot(&scope).await;
        fixture.configure(None);
        fixture.resources.refresh();
        let cancellation = ash_core::CancellationToken::new();
        let next = context(directory, &cancellation, PrepareBoundary::ModelRequest);
        let output = scope.prepare(&next).await.unwrap();
        assert!(mcp_servers(&output).is_empty());
        assert!(output.tools.unwrap().tools.is_empty());
        assert!(snapshot.upgrade().is_none());
        assert_eq!(fixture.starts(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn revoked_mcp_is_not_available_at_tool_admission() {
        let fixture = McpFixture::new();
        let scope = fixture.resources.with_profile(None);
        let directory = fixture.directory.path();
        prepare(&scope, directory).await.unwrap();
        let snapshot = fixture.snapshot(&scope).await;
        fixture.configure(None);
        fixture.resources.refresh();
        let cancellation = ash_core::CancellationToken::new();
        let boundary = context(directory, &cancellation, PrepareBoundary::ToolBatch);
        assert!(scope.revalidate_before_tools());
        let output = scope.prepare(&boundary).await.unwrap();
        assert!(mcp_servers(&output).is_empty());
        assert!(output.tools.unwrap().tools.is_empty());
        assert!(snapshot.upgrade().is_none());
        assert_eq!(fixture.starts(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn finished_mcp_scopes_release_connections_while_resources_remain_alive() {
        let fixture = McpFixture::new();
        let scope = fixture.resources.with_profile(None);
        prepare(&scope, fixture.directory.path()).await.unwrap();
        let snapshot = fixture.snapshot(&scope).await;
        assert!(snapshot.upgrade().is_some());
        drop(scope);
        assert!(snapshot.upgrade().is_none());
        let next_scope = fixture.resources.with_profile(None);
        prepare(&next_scope, fixture.directory.path())
            .await
            .unwrap();
        assert_eq!(fixture.starts(), 2);
    }

    #[tokio::test]
    async fn unselected_mcp_servers_are_not_started() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("extensions.json"),
            r#"{"mcp_servers":[{"name":"broken","command":"ash-mcp-must-not-exist","args":[]}]}"#,
        )
        .unwrap();
        let resources = Mcp::new(Arc::new(AppConfig {
            data_dir: directory.path().into(),
            ..Default::default()
        }));
        let selected = resources.with_profile(Some(&profile("mcp_servers: []")));
        let output = prepare(&selected, directory.path()).await.unwrap();
        assert!(mcp_servers(&output).is_empty());
        assert!(output.tools.unwrap().tools.is_empty());
        assert!(prepare(&resources, directory.path()).await.is_err());
        resources.close().await;
    }

    #[tokio::test]
    async fn explicit_missing_mcp_servers_fail_before_connecting() {
        let directory = tempfile::tempdir().unwrap();
        let resources = Mcp::new(Arc::new(AppConfig {
            data_dir: directory.path().into(),
            ..Default::default()
        }));
        let selected = resources.with_profile(Some(&profile("mcp_servers: [unknown]")));
        let error = prepare(&selected, directory.path()).await.err().unwrap();
        assert!(error.to_string().contains("unknown"));
    }

    #[test]
    fn scoped_extensions_share_invalidation_without_sharing_selection() {
        let config = Arc::new(AppConfig::default());
        let skills = Skills::new(config.clone());
        let mcp = Mcp::new(config);
        let profile = profile("skills: []\nmcp_servers: []");
        let selected_skills = skills.with_profile(Some(&profile));
        let selected_mcp = mcp.with_profile(Some(&profile));
        skills.refresh();
        mcp.refresh();
        assert_eq!(
            selected_skills.revision.load(Ordering::Acquire),
            skills.revision.load(Ordering::Acquire)
        );
        assert_eq!(
            selected_mcp.revision.load(Ordering::Acquire),
            mcp.revision.load(Ordering::Acquire)
        );
        assert!(skills.names.is_none());
        assert!(mcp.names.is_none());
    }

    #[test]
    fn refresh_can_revoke_a_selected_resource() {
        let names = vec!["removed".into()];
        let selected = select(
            Vec::<String>::new(),
            Some(&names),
            String::as_str,
            "skills",
            false,
        )
        .unwrap();
        assert!(selected.is_empty());
    }
}
