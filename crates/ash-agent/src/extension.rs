//! Execution preparation. Sources own resources; only Runner confirms changes.
use ash_core::{
    AshError, ContextRecord, ContextUpdate, EffectiveContext, Extension, PrepareBoundary,
    PrepareContext, ToolContribution,
};
use std::{collections::BTreeSet, sync::Arc};

pub(crate) struct Prepared {
    pub updates: Vec<ContextRecord>,
    pub tools: Vec<(String, ToolContribution)>,
}

// Bound the effective catalog text, including unchanged categories from history.
const MAX_CATALOG_BYTES: usize = 64 * 1024;

pub(crate) fn validate_catalogs(context: &EffectiveContext) -> Result<(), AshError> {
    let bytes = context
        .iter()
        .filter(|record| {
            matches!(
                record.update,
                ContextUpdate::SkillCatalog { .. } | ContextUpdate::McpCatalog { .. }
            )
        })
        .fold(0usize, |bytes, record| {
            bytes.saturating_add(record.model_input().byte_len())
        });
    if bytes > MAX_CATALOG_BYTES {
        return Err(AshError::Config(format!(
            "context catalogs exceed the 64 KiB limit ({bytes} bytes); reduce enabled skills or MCP servers"
        ).into()));
    }
    Ok(())
}

pub(crate) async fn observe(
    extensions: &[Arc<dyn Extension>],
    confirmed: &EffectiveContext,
    context: &PrepareContext<'_>,
) -> Result<Prepared, AshError> {
    let mut sources = BTreeSet::new();
    if !extensions.iter().all(|extension| {
        let source = extension.id();
        !source.is_empty() && sources.insert(source)
    }) {
        return Err(AshError::Config(
            "duplicate or empty preparation source".into(),
        ));
    }

    let mut updates = Vec::new();
    let mut tools = Vec::new();
    for extension in extensions {
        let source = extension.id();
        let observation = async {
            if matches!(context.boundary, PrepareBoundary::ToolBatch) {
                extension.before_tools(context).await
            } else {
                extension.prepare(context).await.map(Some)
            }
        };
        let output = tokio::select! {
            biased;
            () = context.cancellation.cancelled() => return Err(AshError::Cancelled),
            result = tokio::time::timeout(std::time::Duration::from_secs(30), observation) => result.map_err(|_| AshError::Config("extension preparation timed out".into()))??,
        };
        let Some(output) = output else { continue };
        let mut identities = BTreeSet::new();
        let mut records = Vec::new();
        for mut update in output.sections {
            if update.source() != source || !identities.insert(update.kind()) {
                return Err(AshError::Config("conflicting context contribution".into()));
            }
            update.normalize();
            records.push(ContextRecord::new(update));
        }
        records.extend(confirmed.missing_sections(source, &records));
        // A new execution may explicitly adopt a different persisted definition.
        // Within that execution, Core/Profile remain frozen, including compaction.
        if !matches!(context.boundary, PrepareBoundary::Start)
            && matches!(source, "core" | "profile")
        {
            for record in &records {
                if confirmed
                    .iter()
                    .any(|old| old.kind() == record.kind() && old.update != record.update)
                {
                    return Err(AshError::Config(
                        "fixed session prompt cannot change".into(),
                    ));
                }
            }
        }
        updates.extend(records);
        if let Some(contribution) = output.tools {
            tools.push((source.to_owned(), contribution));
        }
    }
    Ok(Prepared { updates, tools })
}

#[cfg(test)]
pub(crate) async fn test_context(agent: &crate::Agent) -> Result<String, AshError> {
    let directory = agent.working_directory();
    let cancellation = ash_core::CancellationToken::new();
    let observed = observe(
        &agent.sources(),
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
    Ok(ash_core::render_system(&observed.updates))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{CatalogEntry, McpServerListing, PrepareOutput, SkillEntry};

    struct SnapshotSource {
        id: &'static str,
        sections: Vec<ContextUpdate>,
    }
    #[async_trait::async_trait]
    impl Extension for SnapshotSource {
        fn id(&self) -> &str {
            self.id
        }
        async fn prepare(&self, _: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
            Ok(PrepareOutput {
                sections: self.sections.clone(),
                tools: None,
            })
        }
    }

    #[tokio::test]
    async fn duplicate_sources_and_duplicate_section_keys_cannot_overwrite_confirmed_facts() {
        let original = ContextRecord::new(ContextUpdate::Section {
            source: "custom".into(),
            key: "guidance".into(),
            text: Some("confirmed".into()),
        });
        let confirmed = EffectiveContext::from_iter([&original]);
        let cancellation = ash_core::CancellationToken::new();
        let context = PrepareContext {
            session_id: ash_core::SessionId::new(),
            message_id: ash_core::MessageId::new(),
            working_directory: std::path::Path::new("."),
            cancellation: &cancellation,
            boundary: PrepareBoundary::ModelRequest,
        };
        let section = |text: &str| ContextUpdate::Section {
            source: "custom".into(),
            key: "guidance".into(),
            text: Some(text.into()),
        };
        let cases: [(Vec<Arc<dyn Extension>>, &str); 3] = [
            (
                vec![Arc::new(SnapshotSource {
                    id: "",
                    sections: vec![],
                })],
                "duplicate or empty preparation source",
            ),
            (
                vec![
                    Arc::new(SnapshotSource {
                        id: "custom",
                        sections: vec![section("first")],
                    }),
                    Arc::new(SnapshotSource {
                        id: "custom",
                        sections: vec![section("second")],
                    }),
                ],
                "duplicate or empty preparation source",
            ),
            (
                vec![Arc::new(SnapshotSource {
                    id: "custom",
                    sections: vec![section("first"), section("second")],
                })],
                "conflicting context contribution",
            ),
        ];
        for (sources, expected) in cases {
            let result = observe(&sources, &confirmed, &context).await;
            assert!(
                matches!(result, Err(AshError::Config(error)) if error.to_string() == expected)
            );
            assert_eq!(confirmed.clone().into_updates(), vec![original.clone()]);
        }
    }

    #[tokio::test]
    async fn invalid_source_ids_are_rejected_before_any_source_prepares() {
        struct UnreachableSource(&'static str);
        #[async_trait::async_trait]
        impl Extension for UnreachableSource {
            fn id(&self) -> &str {
                self.0
            }
            async fn prepare(&self, _: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
                panic!("invalid source lists must not prepare any sources");
            }
        }

        let cancellation = ash_core::CancellationToken::new();
        let context = PrepareContext {
            session_id: ash_core::SessionId::new(),
            message_id: ash_core::MessageId::new(),
            working_directory: std::path::Path::new("."),
            cancellation: &cancellation,
            boundary: PrepareBoundary::Start,
        };
        for id in ["custom", ""] {
            let sources: [Arc<dyn Extension>; 2] = [
                Arc::new(UnreachableSource("custom")),
                Arc::new(UnreachableSource(id)),
            ];
            assert!(
                matches!(observe(&sources, &EffectiveContext::default(), &context).await,
                Err(AshError::Config(error)) if error.to_string() == "duplicate or empty preparation source")
            );
        }
    }

    #[tokio::test]
    async fn sources_cannot_contribute_another_sources_sections() {
        struct WrongSource;
        #[async_trait::async_trait]
        impl Extension for WrongSource {
            fn id(&self) -> &str {
                "instructions"
            }
            async fn prepare(&self, _: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
                Ok(PrepareOutput {
                    sections: vec![ContextUpdate::McpCatalog { servers: vec![] }],
                    tools: None,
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
            matches!(result, Err(AshError::Config(error)) if error.to_string() == "conflicting context contribution")
        );
    }

    #[tokio::test]
    async fn every_request_observes_current_state_without_consuming_the_difference() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Source(AtomicUsize);
        #[async_trait::async_trait]
        impl Extension for Source {
            fn id(&self) -> &str {
                "example"
            }
            async fn prepare(&self, _: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(PrepareOutput {
                    sections: vec![ContextUpdate::Section {
                        source: "example".into(),
                        key: "guidance".into(),
                        text: Some("current".into()),
                    }],
                    tools: None,
                })
            }
        }
        let source = Arc::new(Source(AtomicUsize::new(0)));
        let sources: Vec<Arc<dyn Extension>> = vec![source.clone()];
        let cancellation = ash_core::CancellationToken::new();
        let mut context = PrepareContext {
            session_id: ash_core::SessionId::new(),
            message_id: ash_core::MessageId::new(),
            working_directory: std::path::Path::new("."),
            cancellation: &cancellation,
            boundary: PrepareBoundary::ModelRequest,
        };
        let confirmed = EffectiveContext::default();
        let first = observe(&sources, &confirmed, &context).await.unwrap();
        let retried = observe(&sources, &confirmed, &context).await.unwrap();
        assert_eq!(first.updates, retried.updates);
        assert!(!confirmed.pending(&retried.updates).is_empty());
        assert!(confirmed
            .updated(&first.updates)
            .pending(&retried.updates)
            .is_empty());
        context.boundary = PrepareBoundary::ToolBatch;
        assert!(observe(&sources, &confirmed, &context)
            .await
            .unwrap()
            .updates
            .is_empty());
        assert_eq!(source.0.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn fixed_prompt_observations_preserve_frozen_rendering_when_typed_values_are_unchanged() {
        let sources: Vec<Arc<dyn Extension>> = ["core", "profile"]
            .into_iter()
            .map(|source| {
                Arc::new(crate::prompt::PromptInstructions {
                    source,
                    text: Some(format!("{source} guidance")),
                }) as Arc<dyn Extension>
            })
            .collect();
        let records = ["core", "profile"].map(|source| {
            let mut record = ContextRecord::new(ContextUpdate::Section {
                source: source.into(),
                key: "guidance".into(),
                text: Some(format!("{source} guidance")),
            });
            record.text = format!("legacy {source} body");
            record.model_text = format!("legacy {source} update wrapper");
            record
        });
        let confirmed = EffectiveContext::from_iter(&records);
        let cancellation = ash_core::CancellationToken::new();
        for boundary in [PrepareBoundary::Start, PrepareBoundary::ModelRequest] {
            let prepared = observe(
                &sources,
                &confirmed,
                &PrepareContext {
                    session_id: ash_core::SessionId::new(),
                    message_id: ash_core::MessageId::new(),
                    working_directory: std::path::Path::new("."),
                    cancellation: &cancellation,
                    boundary,
                },
            )
            .await
            .unwrap();
            assert_eq!(prepared.updates.len(), 2);
            for (old, observed) in records.iter().zip(&prepared.updates) {
                assert_eq!(observed.update, old.update);
                assert_ne!(observed.text, old.text);
                assert_ne!(observed.model_text, old.model_text);
            }
            let pending = confirmed.pending(&prepared.updates);
            assert!(pending.is_empty());
            assert_eq!(confirmed.updated(&pending), confirmed);
        }
    }

    #[test]
    fn catalog_budget_includes_retained_categories_and_revocation_releases_it() {
        let skills = ContextRecord::new(ContextUpdate::SkillCatalog {
            entries: vec![SkillEntry {
                name: "review".into(),
                description: "s".repeat(MAX_CATALOG_BYTES / 2),
                tools: vec![],
            }],
        });
        let mcp = ContextRecord::new(ContextUpdate::McpCatalog {
            servers: vec![McpServerListing {
                name: "server".into(),
                description: String::new(),
                instructions: String::new(),
                tools: vec![CatalogEntry {
                    name: "tool".into(),
                    description: "m".repeat(MAX_CATALOG_BYTES / 2),
                }],
            }],
        });
        validate_catalogs(&EffectiveContext::from_iter([&skills])).unwrap();
        validate_catalogs(&EffectiveContext::from_iter([&mcp])).unwrap();
        let combined = EffectiveContext::from_iter([&skills, &mcp]);
        assert!(validate_catalogs(&combined).is_err());
        let revoke = ContextRecord::new(ContextUpdate::SkillCatalog { entries: vec![] });
        validate_catalogs(&combined.updated(&[revoke])).unwrap();
    }

    #[test]
    fn catalog_budget_counts_rendered_bytes_after_metadata_escaping() {
        let catalog = ContextRecord::new(ContextUpdate::SkillCatalog {
            entries: vec![SkillEntry {
                name: "review".into(),
                description: "&".repeat(MAX_CATALOG_BYTES / 4),
                tools: vec![],
            }],
        });
        assert!(
            matches!(validate_catalogs(&EffectiveContext::from_iter([&catalog])), Err(AshError::Config(error)) if error.to_string().contains("64 KiB"))
        );
    }
}
