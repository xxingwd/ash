//! Execution preparation. Sources own resources; only Runner confirms changes.
use ash_core::{
    AshError, ContextUpdate, EffectiveContext, Extension, ExtensionKind, PrepareBoundary,
    PrepareContext, PrepareOutput,
};
use std::{collections::BTreeSet, sync::Arc};

pub(crate) struct Prepared {
    pub updates: Vec<ContextUpdate>,
    pub revisions: std::collections::BTreeMap<ExtensionKind, u64>,
    pub tools: Vec<(ExtensionKind, Vec<Arc<dyn ash_core::Tool>>)>,
}

// Bound the effective catalog text, including unchanged categories from history.
const MAX_CATALOG_BYTES: usize = 64 * 1024;

pub(crate) fn validate_catalogs(context: &EffectiveContext) -> Result<(), AshError> {
    let bytes = context
        .iter()
        .filter(|update| {
            matches!(
                update,
                ContextUpdate::SkillCatalog { .. }
                    | ContextUpdate::McpCatalog { .. }
                    | ContextUpdate::Agents { .. }
            )
        })
        .fold(0usize, |bytes, update| {
            bytes.saturating_add(update.byte_len())
        });
    if bytes > MAX_CATALOG_BYTES {
        return Err(AshError::Config(format!(
            "context catalogs exceed the 64 KiB limit ({bytes} bytes); reduce enabled skills, MCP servers or Agent names"
        )));
    }
    Ok(())
}

pub(crate) async fn observe(
    extensions: &[Arc<dyn Extension>],
    revisions: &std::collections::BTreeMap<ExtensionKind, u64>,
    context: &PrepareContext<'_>,
) -> Result<Prepared, AshError> {
    let mut observed_revisions = std::collections::BTreeMap::new();
    let mut updates = Vec::new();
    let mut tools = Vec::new();
    let mut kinds = BTreeSet::new();
    for extension in extensions {
        let kind = extension.kind();
        let revision = extension.revision();
        if !kinds.insert(kind) {
            return Err(AshError::Config("duplicate preparation source".into()));
        }
        let observe = match context.boundary {
            PrepareBoundary::Start => true,
            PrepareBoundary::ModelRequest => {
                kind == ExtensionKind::Collaboration || revisions.get(&kind) != Some(&revision)
            }
            PrepareBoundary::ToolBatch => kind == ExtensionKind::Instructions,
        };
        if !observe {
            continue;
        }
        let output = tokio::select! {
            biased;
            () = context.cancellation.cancelled() => return Err(AshError::Cancelled),
            result = tokio::time::timeout(std::time::Duration::from_secs(30), extension.prepare(context)) => result.map_err(|_| AshError::Config("extension preparation timed out".into()))??,
        };
        observed_revisions.insert(kind, revision);
        let (output_kind, contributions, refreshed) = match output {
            PrepareOutput::Unchanged => continue,
            PrepareOutput::Instructions { files } => (
                ExtensionKind::Instructions,
                vec![ContextUpdate::Instructions { files }],
                None,
            ),
            PrepareOutput::Skills {
                catalog,
                active,
                tools,
            } => (
                ExtensionKind::Skills,
                vec![
                    ContextUpdate::SkillCatalog { entries: catalog },
                    ContextUpdate::ActiveSkill { skill: active },
                ],
                tools,
            ),
            PrepareOutput::Mcp { servers, tools } => (
                ExtensionKind::Mcp,
                vec![ContextUpdate::McpCatalog { servers }],
                tools,
            ),
            PrepareOutput::Collaboration { agents, tools } => (
                ExtensionKind::Collaboration,
                vec![ContextUpdate::Agents { agents }],
                tools,
            ),
        };
        if output_kind != kind {
            return Err(AshError::Config("conflicting context contribution".into()));
        }
        for mut update in contributions {
            update.normalize();
            updates.push(update);
        }
        if let Some(refreshed) = refreshed {
            tools.push((kind, refreshed));
        }
    }
    Ok(Prepared {
        updates,
        tools,
        revisions: observed_revisions,
    })
}

#[cfg(test)]
pub(crate) async fn test_context(agent: &crate::Agent) -> Result<String, AshError> {
    let directory = agent.working_directory();
    let cancellation = ash_core::CancellationToken::new();
    let observed = observe(
        &agent.extensions,
        &Default::default(),
        &PrepareContext {
            session_id: ash_core::SessionId::new(),
            message_id: ash_core::MessageId::new(),
            working_directory: &directory,
            cancellation: &cancellation,
            boundary: PrepareBoundary::Start,
        },
    )
    .await?;
    Ok(observed
        .updates
        .iter()
        .map(|update| update.model_input().text())
        .collect::<Vec<_>>()
        .join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{CatalogEntry, McpServerListing, SkillEntry};

    #[tokio::test]
    async fn source_kind_must_match_its_typed_output() {
        struct WrongSource;
        #[async_trait::async_trait]
        impl Extension for WrongSource {
            fn kind(&self) -> ExtensionKind {
                ExtensionKind::Instructions
            }
            async fn prepare(&self, _: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
                Ok(PrepareOutput::Mcp {
                    servers: vec![],
                    tools: Some(vec![]),
                })
            }
        }
        let cancellation = ash_core::CancellationToken::new();
        let result = observe(
            &[Arc::new(WrongSource)],
            &Default::default(),
            &PrepareContext {
                session_id: ash_core::SessionId::new(),
                message_id: ash_core::MessageId::new(),
                working_directory: std::path::Path::new("."),
                cancellation: &cancellation,
                boundary: PrepareBoundary::Start,
            },
        )
        .await;
        assert!(
            matches!(result, Err(AshError::Config(error)) if error == "conflicting context contribution")
        );
    }

    #[tokio::test]
    async fn invalidation_during_observation_is_not_acknowledged_and_skipped_sources_keep_their_versions(
    ) {
        use std::sync::atomic::{AtomicU64, Ordering};
        struct Changing(AtomicU64);
        #[async_trait::async_trait]
        impl Extension for Changing {
            fn kind(&self) -> ExtensionKind {
                ExtensionKind::Skills
            }
            fn revision(&self) -> u64 {
                self.0.load(Ordering::SeqCst)
            }
            async fn prepare(
                &self,
                _: &PrepareContext<'_>,
            ) -> Result<ash_core::PrepareOutput, AshError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(ash_core::PrepareOutput::default())
            }
        }
        let source = Arc::new(Changing(AtomicU64::new(0)));
        let sources: Vec<Arc<dyn Extension>> = vec![source.clone()];
        let cancellation = ash_core::CancellationToken::new();
        let mut context = PrepareContext {
            session_id: ash_core::SessionId::new(),
            message_id: ash_core::MessageId::new(),
            working_directory: std::path::Path::new("."),
            cancellation: &cancellation,
            boundary: PrepareBoundary::Start,
        };
        let first = observe(&sources, &Default::default(), &context)
            .await
            .unwrap();
        assert_eq!(first.revisions.get(&ExtensionKind::Skills), Some(&0));
        context.boundary = PrepareBoundary::ModelRequest;
        let second = observe(&sources, &first.revisions, &context).await.unwrap();
        assert_eq!(source.revision(), 2);
        assert_eq!(second.revisions.get(&ExtensionKind::Skills), Some(&1));
        context.boundary = PrepareBoundary::ToolBatch;
        let skipped = observe(&sources, &second.revisions, &context)
            .await
            .unwrap();
        assert!(skipped.revisions.is_empty());
        assert_eq!(source.revision(), 2);
    }

    #[test]
    fn catalog_budget_includes_retained_categories_and_revocation_releases_it() {
        let skills = ContextUpdate::SkillCatalog {
            entries: vec![SkillEntry {
                name: "review".into(),
                description: "s".repeat(MAX_CATALOG_BYTES / 2),
                tools: vec![],
            }],
        };
        let mcp = ContextUpdate::McpCatalog {
            servers: vec![McpServerListing {
                name: "server".into(),
                description: String::new(),
                instructions: String::new(),
                tools: vec![CatalogEntry {
                    name: "tool".into(),
                    description: "m".repeat(MAX_CATALOG_BYTES / 2),
                }],
            }],
        };
        validate_catalogs(&EffectiveContext::from_iter([&skills])).unwrap();
        validate_catalogs(&EffectiveContext::from_iter([&mcp])).unwrap();
        let combined = EffectiveContext::from_iter([&skills, &mcp]);
        assert!(validate_catalogs(&combined).is_err());
        let revoke = ContextUpdate::SkillCatalog { entries: vec![] };
        let updated = combined.updated(&[revoke]);
        validate_catalogs(&updated).unwrap();
    }

    #[test]
    fn catalog_budget_counts_rendered_bytes_after_metadata_escaping() {
        let catalog = ContextUpdate::SkillCatalog {
            entries: vec![SkillEntry {
                name: "review".into(),
                description: "&".repeat(MAX_CATALOG_BYTES / 4),
                tools: vec![],
            }],
        };
        assert!(
            matches!(validate_catalogs(&EffectiveContext::from_iter([&catalog])), Err(AshError::Config(error)) if error.contains("64 KiB"))
        );
    }
}
