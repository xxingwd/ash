use super::*;
use ash_core::{
    ContextRecord, ContextUpdate, InstructionFile, Item, ModelContext, SummaryProgress,
};
use std::path::PathBuf;

#[tokio::test]
async fn bot_profile_selects_extensions_per_session_without_changing_global_settings() {
    struct BotModel;
    impl ModelClient for BotModel {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            assert!(request.context.effective_context().skills().is_empty());
            assert!(request.context.effective_context().active_skill().is_none());
            assert!(request.tools.iter().any(|tool| tool.name == "spawn_agent"));
            assert!(!request
                .tools
                .iter()
                .any(|tool| matches!(tool.name.as_str(), "bash" | "edit" | "write")));
            Fake::new(false).stream(request)
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let app = open(directory.path(), Arc::new(BotModel)).await;
    app.save_extension_configuration(crate::ExtensionConfiguration {
        mcp_servers: vec![crate::McpExtension {
            enabled: true,
            config: ash_agent::McpServerConfig {
                name: "offline".into(),
                command: "ash-mcp-must-not-exist".into(),
                args: vec![],
                env: None,
            },
        }],
        ..Default::default()
    })
    .await
    .unwrap();
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let bot = SessionId::new();
    app.create_session(bot, project.id, Some("bot".into()), None)
        .await
        .unwrap();
    send(&app, bot, MessageId::new(), "hello".into(), None)
        .await
        .unwrap();
    app.drain(bot).await.unwrap();
    assert_eq!(
        app.session(bot).await.unwrap().last_result,
        Some(MessageResult::Stopped(StopReason::EndTurn))
    );

    let ordinary = SessionId::new();
    app.create_session(ordinary, project.id, None, None)
        .await
        .unwrap();
    send(&app, ordinary, MessageId::new(), "work".into(), None)
        .await
        .unwrap();
    app.drain(ordinary).await.unwrap();
    assert!(matches!(
        app.session(ordinary).await.unwrap().last_result,
        Some(MessageResult::Failed(_))
    ));
    assert!(app.extension_configuration().await.unwrap().mcp_servers[0].enabled);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn historical_agent_snapshots_are_plain_text_not_effective_context() {
    struct HistoricalModel(String);
    impl ModelClient for HistoricalModel {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            assert!(request
                .context
                .history()
                .iter()
                .flat_map(|(_, items)| items)
                .any(|item| matches!(item.as_ref(), Item::Text(text) if text == &self.0)));
            assert!(request.tools.iter().any(|tool| tool.name == "list_agents"));
            Fake::new(false).stream(request)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    let historical =
        "Historical Agent snapshot (not live): historical name, running=true, queued=7".to_owned();
    store
        .send(branch, MessageId::new(), "old task".into(), None, None)
        .await
        .unwrap();
    let (_, execution) = store.claim(branch).await.unwrap().unwrap();
    let part = Part::text(historical.clone());
    store
        .confirm(
            execution.id,
            vec![part.clone(), Part::text("old answer")],
            Usage::default(),
            vec![],
        )
        .await
        .unwrap();
    store
        .finish(
            execution.id,
            MessageResult::Stopped(StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
    store.close().await.unwrap();

    let app = open(dir.path(), Arc::new(HistoricalModel(historical.clone()))).await;
    assert_eq!(app.message(execution.id).await.unwrap().parts[0], part);
    send(&app, session, MessageId::new(), "next task".into(), None)
        .await
        .unwrap();
    app.drain(session).await.unwrap();
    assert_eq!(
        app.session(session).await.unwrap().last_result,
        Some(MessageResult::Stopped(StopReason::EndTurn))
    );
    let history = app.export_history(session).await.unwrap();
    let recorded = history
        .iter()
        .flat_map(|message| &message.parts)
        .filter_map(|part| match &part.body {
            PartBody::Text { text } if text == &historical => Some(text),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        recorded,
        [&historical],
        "New executions do not append live Agent overviews"
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn summary_covering_a_migrated_baseline_covers_its_historical_text_but_not_the_tail() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    let rule = ContextRecord::new(ContextUpdate::Instructions {
        files: vec![InstructionFile {
            path: "/past/AGENTS.md".into(),
            body: "historical rule".into(),
        }],
    });
    let historical = Part::text("Historical Agent context snapshot (not live)");
    let baseline = Part::new(PartBody::ContextBaseline {
        values: vec![rule.clone()],
        system: ash_core::render_system(std::slice::from_ref(&rule)),
    });
    store
        .send(branch, MessageId::new(), "task".into(), None, None)
        .await
        .unwrap();
    let (_, execution) = store.claim(branch).await.unwrap().unwrap();
    store
        .confirm(
            execution.id,
            vec![
                historical.clone(),
                baseline.clone(),
                Part::text("retained tail"),
            ],
            Usage::default(),
            vec![],
        )
        .await
        .unwrap();
    store
        .confirm(
            execution.id,
            vec![Part::new(PartBody::Summary {
                progress: SummaryProgress::Finished {
                    text: "summary".into(),
                    covered_through: execution.id,
                    covered_part: Some(baseline.id),
                    elapsed_seconds: 0,
                },
            })],
            Usage::default(),
            vec![],
        )
        .await
        .unwrap();
    store
        .finish(
            execution.id,
            MessageResult::Stopped(StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
    store.close().await.unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let model = crate::context::load(&store, branch, None, "p/m", "openai", "m", 32)
        .await
        .unwrap()
        .model;
    let text = model
        .history()
        .iter()
        .flat_map(|(_, items)| items)
        .filter_map(|item| match item.as_ref() {
            Item::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(text, ["retained tail"]);
    assert_eq!(model.effective_context().into_updates(), [rule]);
    assert_eq!(
        store.message(execution.id).await.unwrap().parts[0],
        historical
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn oversized_catalogs_fail_before_context_commit_and_can_be_reduced_for_retry() {
    let dir = tempfile::tempdir().unwrap();
    let names = (0..100)
        .map(|index| format!("budget-{index}"))
        .collect::<Vec<_>>();
    for name in &names {
        let directory = dir.path().join(".agents/skills").join(name);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: {}\n---\nSkill body",
                "d".repeat(1024)
            ),
        )
        .unwrap();
    }
    let fake = Fake::new(false);
    let app = open(dir.path(), fake.clone()).await;
    let id = root(&app, dir.path()).await;
    send(&app, id, MessageId::new(), "inspect".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    assert!(
        matches!(app.session(id).await.unwrap().last_result, Some(MessageResult::Failed(error)) if error.contains("context catalogs exceed the 64 KiB limit"))
    );
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    let snapshot = app.export_history(id).await.unwrap();
    assert!(snapshot
        .iter()
        .flat_map(|message| &message.parts)
        .all(|part| !matches!(part.body, PartBody::Context { .. })));

    app.save_extension_configuration(crate::ExtensionConfiguration {
        disabled_skills: names.into_iter().collect(),
        ..Default::default()
    })
    .await
    .unwrap();
    send(&app, id, MessageId::new(), "retry".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        app.session(id).await.unwrap().last_result,
        Some(MessageResult::Stopped(StopReason::EndTurn))
    );
    app.shutdown().await.unwrap();
}

struct NestedRules(AtomicUsize);
impl ModelClient for NestedRules {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let count = self.0.fetch_add(1, Ordering::SeqCst);
        let (_, items) = request.context.current().unwrap();
        if count == 0 {
            assert!(request
                .system
                .as_deref()
                .is_some_and(|system| system.contains("Root rule")));
            assert!(items.iter().all(|item| !matches!(
                item.as_ref(),
                Item::Context(record) if matches!(&record.update, ContextUpdate::Instructions { .. })
            )));
        }
        let calls = items
            .iter()
            .filter_map(|item| item.tool_call())
            .collect::<Vec<_>>();
        let tool = |name: &str, args: serde_json::Value| ModelEvent::ToolCall {
            id: ash_core::ToolCallId::new(),
            name: name.into(),
            arguments: args.to_string(),
        };
        let events = match count {
            0 => vec![
                tool(
                    "write",
                    serde_json::json!({"path":"nested/created.txt","content":"once"}),
                ),
                tool("bash", serde_json::json!({"command":"touch batch-effect"})),
            ],
            1 => {
                assert_eq!(calls.len(), 2);
                assert!(calls.iter().all(|call| call.result.is_ok()));
                assert!(!request.context.context_updates().iter().any(|record|matches!(&record.update,ContextUpdate::Instructions {files} if files.iter().any(|file|file.body=="Nested rule"))));
                vec![ModelEvent::Text("done".into())]
            }
            _ => panic!("nested instructions must not require another model decision"),
        };
        Ok(Box::pin(futures::stream::iter(
            events
                .into_iter()
                .chain([ModelEvent::Stop(StopReason::EndTurn)])
                .map(Ok),
        )))
    }
}
#[tokio::test]
async fn nested_rules_do_not_extend_the_working_directory_scope() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("nested")).unwrap();
    std::fs::write(dir.path().join("AGENTS.md"), "Root rule").unwrap();
    std::fs::write(dir.path().join("nested/AGENTS.md"), "Nested rule").unwrap();
    let model = Arc::new(NestedRules(AtomicUsize::new(0)));
    let app = open(dir.path(), model.clone()).await;
    let id = root(&app, dir.path()).await;
    send(&app, id, MessageId::new(), "write nested file".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    assert_eq!(model.0.load(Ordering::SeqCst), 2);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("nested/created.txt")).unwrap(),
        "once"
    );
    assert!(dir.path().join("batch-effect").exists());
    let snapshot = app.export_history(id).await.unwrap();
    let updates = snapshot
        .iter()
        .flat_map(|message| &message.parts)
        .filter_map(|part| match &part.body {
            PartBody::Context {
                update:
                    ContextRecord {
                        update: ContextUpdate::Instructions { files },
                        ..
                    },
            } => Some(files),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(updates.is_empty());
    assert!(snapshot
        .iter()
        .flat_map(|message| &message.parts)
        .any(|part| matches!(part.body, PartBody::ContextBaseline { .. })));
    app.shutdown().await.unwrap();
}

struct ChangedRules {
    calls: AtomicUsize,
    directory: PathBuf,
}
impl ModelClient for ChangedRules {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let count = self.calls.fetch_add(1, Ordering::SeqCst);
        let (_, items) = request.context.current().unwrap();
        let calls = items
            .iter()
            .filter_map(|item| item.tool_call())
            .collect::<Vec<_>>();
        let write = || ModelEvent::ToolCall {
            id: ash_core::ToolCallId::new(),
            name: "write".into(),
            arguments: serde_json::json!({"path":"created.txt","content":"once"}).to_string(),
        };
        let events = match count {
            0 => {
                std::fs::write(self.directory.join("AGENTS.md"), "Changed cwd rule").unwrap();
                vec![
                    write(),
                    ModelEvent::ToolCall {
                        id: ash_core::ToolCallId::new(),
                        name: "bash".into(),
                        arguments: serde_json::json!({"command":"touch blocked-effect"})
                            .to_string(),
                    },
                ]
            }
            1 => {
                assert_eq!(calls.len(), 2);
                assert!(calls.iter().all(|call| call
                    .result
                    .as_ref()
                    .is_err_and(|error| error.contains("Not executed"))));
                assert!(!self.directory.join("created.txt").exists());
                assert!(!self.directory.join("blocked-effect").exists());
                assert!(request.context.context_updates().iter().any(|record| matches!(&record.update, ContextUpdate::Instructions { files } if files.iter().any(|file| file.body == "Changed cwd rule"))));
                vec![write()]
            }
            2 => {
                assert!(calls.last().unwrap().result.is_ok());
                vec![ModelEvent::Text("done".into())]
            }
            _ => panic!("stable instructions must not trigger repeated decisions"),
        };
        Ok(Box::pin(futures::stream::iter(
            events
                .into_iter()
                .chain([ModelEvent::Stop(StopReason::EndTurn)])
                .map(Ok),
        )))
    }
}

#[tokio::test]
async fn changed_cwd_rules_require_a_new_decision_before_any_batch_effect() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("AGENTS.md"), "Original cwd rule").unwrap();
    let model = Arc::new(ChangedRules {
        calls: AtomicUsize::new(0),
        directory: dir.path().into(),
    });
    let app = open(dir.path(), model.clone()).await;
    let id = root(&app, dir.path()).await;
    send(&app, id, MessageId::new(), "write a file".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    assert_eq!(model.calls.load(Ordering::SeqCst), 3);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("created.txt")).unwrap(),
        "once"
    );
    assert!(!dir.path().join("blocked-effect").exists());
    let snapshot = app.export_history(id).await.unwrap();
    let updates = snapshot
        .iter()
        .flat_map(|message| &message.parts)
        .filter(|part| {
            matches!(
                part.body,
                PartBody::Context {
                    update: ContextRecord {
                        update: ContextUpdate::Instructions { .. },
                        ..
                    }
                }
            )
        })
        .count();
    assert_eq!(updates, 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn compaction_reload_fork_and_copy_preserve_context_facts_and_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let id = store_root(&store, dir.path()).await;
    let branch = store.session(id).await.unwrap().selected_branch_id;
    let rule = ContextRecord::new(ContextUpdate::Instructions {
        files: vec![InstructionFile {
            path: "/past/AGENTS.md".into(),
            body: "historical rule".into(),
        }],
    });
    let revoke = ContextRecord::new(ContextUpdate::Instructions { files: vec![] });
    async fn response(store: &Store, branch: BranchId, update: ContextRecord) -> Arc<Message> {
        store
            .send(branch, MessageId::new(), "input".into(), None, None)
            .await
            .unwrap();
        let (_, execution) = store.claim(branch).await.unwrap().unwrap();
        store
            .confirm(
                execution.id,
                vec![
                    Part::new(PartBody::Context { update }),
                    Part::text("answer"),
                ],
                Usage::default(),
                vec![],
            )
            .await
            .unwrap();
        store
            .finish(
                execution.id,
                MessageResult::Stopped(StopReason::EndTurn),
                Usage::default(),
            )
            .await
            .unwrap()
    }
    let first = response(&store, branch, rule.clone()).await;
    let compact = store.compact(branch).await.unwrap();
    store
        .confirm(
            compact.id,
            vec![
                Part::new(PartBody::Summary {
                    progress: SummaryProgress::Finished {
                        text: "summary".into(),
                        covered_part: None,
                        covered_through: first.id,
                        elapsed_seconds: 0,
                    },
                }),
                Part::new(PartBody::ContextBaseline {
                    values: vec![rule.clone()],
                    system: ash_core::render_system(std::slice::from_ref(&rule)),
                }),
            ],
            Usage::default(),
            vec![],
        )
        .await
        .unwrap();
    store
        .finish(
            compact.id,
            MessageResult::Stopped(StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
    let restored = crate::context::load(&store, branch, None, "p/m", "openai", "m", 32)
        .await
        .unwrap()
        .model;
    assert_eq!(restored.baseline(), Some(std::slice::from_ref(&rule)));
    assert_eq!(
        restored.system(),
        Some(ash_core::render_system(std::slice::from_ref(&rule)).as_str())
    );
    response(&store, branch, revoke.clone()).await;
    let loaded = crate::context::load(&store, branch, None, "p/m", "openai", "m", 32)
        .await
        .unwrap()
        .model;
    assert_eq!(loaded.baseline(), Some(std::slice::from_ref(&rule)));
    assert_eq!(loaded.effective_context().into_updates(), vec![revoke]);
    let copy = SessionId::new();
    store.copy_session(id, copy).await.unwrap();
    let copy_branch = store.session(copy).await.unwrap().selected_branch_id;
    assert_eq!(
        crate::context::load(&store, copy_branch, None, "p/m", "openai", "m", 32)
            .await
            .unwrap()
            .model,
        loaded
    );
    let fork = BranchId::new();
    store
        .fork(
            id,
            fork,
            Some(first.id),
            store.session(id).await.unwrap().revision,
        )
        .await
        .unwrap();
    let before = crate::context::load(&store, fork, None, "p/m", "openai", "m", 32)
        .await
        .unwrap()
        .model;
    assert_eq!(before.effective_context().into_updates(), vec![rule]);
    store.close().await.unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    assert_eq!(
        crate::context::load(&store, copy_branch, None, "p/m", "openai", "m", 32)
            .await
            .unwrap()
            .model,
        loaded
    );
    store.close().await.unwrap();
}

#[test]
fn live_compaction_matches_restored_projection_with_later_updates() {
    let rule = ContextRecord::new(ContextUpdate::Instructions {
        files: vec![InstructionFile {
            path: "past".into(),
            body: "old".into(),
        }],
    });
    let revoke = ContextRecord::new(ContextUpdate::Instructions { files: vec![] });
    let mut live = ModelContext::default();
    live.push("old".into(), vec![Arc::new(Item::Context(rule.clone()))]);
    live.push(
        "retained".into(),
        vec![Arc::new(Item::Context(revoke.clone()))],
    );
    live.compact(1, "summary".into()).unwrap();
    let system = ash_core::render_system(std::slice::from_ref(&revoke));
    let mut restored = ModelContext::default()
        .with_summary("summary".into())
        .with_baseline(vec![revoke], system);
    restored.push("retained".into(), Vec::new());
    assert_eq!(live, restored);
}

#[tokio::test]
async fn deleting_rules_revokes_their_context_once_and_stable_executions_do_not_append() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("AGENTS.md");
    std::fs::write(&path, "rule").unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let id = root(&app, dir.path()).await;
    for index in 0..3 {
        if index == 1 {
            std::fs::remove_file(&path).unwrap();
        }
        send(&app, id, MessageId::new(), "inspect".into(), None)
            .await
            .unwrap();
        app.drain(id).await.unwrap();
    }
    let snapshot = app.export_history(id).await.unwrap();
    let assistants = snapshot
        .iter()
        .filter(|message| message.role() == ash_core::Role::Assistant)
        .collect::<Vec<_>>();
    let updates = assistants
        .iter()
        .flat_map(|message| &message.parts)
        .filter_map(|part| match &part.body {
            PartBody::Context {
                update:
                    ContextRecord {
                        update: ContextUpdate::Instructions { files },
                        ..
                    },
            } => Some(files),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(updates.len(), 1);
    assert!(!updates[0]
        .iter()
        .any(|file| file.path == path.to_string_lossy()));
    assert!(assistants[0].parts.iter().any(|part| matches!(&part.body,
        PartBody::ContextBaseline { values, .. } if values.iter().any(|record| matches!(&record.update,
            ContextUpdate::Instructions { files } if files.iter().any(|file| file.path == path.to_string_lossy())
        ))
    )));
    assert!(assistants[2]
        .parts
        .iter()
        .all(|part| !matches!(part.body, PartBody::Context { .. })));
    app.shutdown().await.unwrap();
}

struct SkillTools;
impl ModelClient for SkillTools {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        assert!(
            request.tools.iter().any(|tool| tool.name == "skill"),
            "Profiles retain the skill loader"
        );
        assert!(
            !request.tools.iter().any(|tool| tool.name == "write"),
            "strict profiles do not activate unlisted skill tools"
        );
        assert!(
            !request.tools.iter().any(|tool| tool.name == "edit"),
            "unselected capabilities stay restricted"
        );
        assert!(request
            .context
            .effective_context()
            .active_skill()
            .is_some_and(|skill| skill.name == "demo"));
        Fake::new(false).stream(request)
    }
}
#[tokio::test]
async fn global_skill_starts_without_expanding_a_strict_profile() {
    let dir = tempfile::tempdir().unwrap();
    let skills = dir.path().join(".agents/skills/demo");
    std::fs::create_dir_all(&skills).unwrap();
    std::fs::write(
        skills.join("SKILL.md"),
        "---\nname: demo\ndescription: Demo\n---\nSkill body",
    )
    .unwrap();
    let app = App::open(
        AppConfig {
            data_dir: dir.path().into(),
            profile: "explore".into(),
            skill: Some("demo".into()),
            ..Default::default()
        },
        models(Arc::new(SkillTools)),
    )
    .await
    .unwrap();
    let id = root(&app, dir.path()).await;
    send(&app, id, MessageId::new(), "inspect".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    assert_eq!(
        app.session(id).await.unwrap().last_result,
        Some(MessageResult::Stopped(StopReason::EndTurn))
    );
    app.shutdown().await.unwrap();
}

struct NoActiveSkill;
impl ModelClient for NoActiveSkill {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        assert!(request.context.effective_context().active_skill().is_none());
        assert!(request.tools.iter().any(|tool| tool.name == "skill"));
        Fake::new(false).stream(request)
    }
}
#[tokio::test]
async fn profiles_do_not_activate_a_global_skill_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let skills = dir.path().join(".agents/skills/demo");
    std::fs::create_dir_all(&skills).unwrap();
    std::fs::write(
        skills.join("SKILL.md"),
        "---\nname: demo\ndescription: Demo\ntools: [write]\n---\nSkill body",
    )
    .unwrap();
    let app = App::open(
        AppConfig {
            data_dir: dir.path().into(),
            profile: "explore".into(),
            ..AppConfig::default()
        },
        models(Arc::new(NoActiveSkill)),
    )
    .await
    .unwrap();
    let id = root(&app, dir.path()).await;
    send(&app, id, MessageId::new(), "inspect".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    assert_eq!(
        app.session(id).await.unwrap().last_result,
        Some(MessageResult::Stopped(StopReason::EndTurn))
    );
    app.shutdown().await.unwrap();
}

struct ContinuationModel(std::sync::Mutex<Vec<bool>>);
impl ModelClient for ContinuationModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let reusable = request
            .context
            .history()
            .iter()
            .flat_map(|(_, items)| items)
            .any(|item| matches!(item.as_ref(), Item::Continuation(_)));
        self.0.lock().unwrap().push(reusable);
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Continuation(ash_core::Continuation {
                tools_hash: None,
                protocol: "openai".into(),
                model: "m".into(),
                data: serde_json::json!({"opaque":"private"}),
            })),
            Ok(ModelEvent::Text("answer".into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}
#[tokio::test]
async fn stable_tools_preserve_continuations_across_executions_and_restart_but_revocation_invalidates(
) {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(ContinuationModel(Default::default()));
    let app = open(dir.path(), model.clone()).await;
    let id = root(&app, dir.path()).await;
    for _ in 0..2 {
        send(&app, id, MessageId::new(), "inspect".into(), None)
            .await
            .unwrap();
        app.drain(id).await.unwrap();
    }
    assert_eq!(*model.0.lock().unwrap(), vec![false, true]);
    app.shutdown().await.unwrap();
    let app = open(dir.path(), model.clone()).await;
    send(&app, id, MessageId::new(), "after restart".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    let disabled = ash_agent::Skill::discover(dir.path())
        .unwrap()
        .into_iter()
        .map(|skill| skill.name)
        .collect();
    app.save_extension_configuration(crate::ExtensionConfiguration {
        disabled_skills: disabled,
        ..Default::default()
    })
    .await
    .unwrap();
    send(&app, id, MessageId::new(), "after revocation".into(), None)
        .await
        .unwrap();
    app.drain(id).await.unwrap();
    assert_eq!(*model.0.lock().unwrap(), vec![false, true, true, false]);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn oversized_extension_configuration_is_rejected_without_replacing_the_saved_file() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    app.save_extension_configuration(crate::ExtensionConfiguration::default())
        .await
        .unwrap();
    let path = dir.path().join("extensions.json");
    let saved = std::fs::read(&path).unwrap();
    let oversized = crate::ExtensionConfiguration {
        disabled_skills: ["x".repeat(16 * 1024 * 1024)].into(),
        ..Default::default()
    };

    let result = app.save_extension_configuration(oversized).await;

    assert!(matches!(result, Err(AshError::App(AppError::Overloaded))));
    assert_eq!(std::fs::read(path).unwrap(), saved);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn saving_extensions_after_shutdown_preserves_the_last_accepted_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let original = crate::ExtensionConfiguration::default();
    app.save_extension_configuration(original).await.unwrap();
    let path = dir.path().join("extensions.json");
    let saved = std::fs::read(&path).unwrap();
    app.shutdown().await.unwrap();
    let changed = crate::ExtensionConfiguration {
        disabled_skills: ["review".to_owned()].into(),
        ..Default::default()
    };
    assert!(matches!(
        app.save_extension_configuration(changed).await,
        Err(AshError::App(AppError::StorageUnavailable))
    ));
    assert_eq!(std::fs::read(path).unwrap(), saved);
}
