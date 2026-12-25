use super::*;
use ash_core::{
    ContextRecord, ContextUpdate, Extension, ModelItem, PrepareContext, PrepareOutput,
    ToolContribution, ToolPolicy,
};

struct ExtensionTool {
    description_bytes: usize,
}

#[async_trait::async_trait]
impl Extension for ExtensionTool {
    fn id(&self) -> &str {
        "extension"
    }

    async fn prepare(&self, _: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        Ok(PrepareOutput {
            sections: vec![ContextUpdate::Section {
                source: self.id().into(),
                key: "guidance".into(),
                text: Some("new external instructions".into()),
            }],
            tools: Some(ToolContribution {
                policy: ToolPolicy::Selected,
                tools: vec![ash_core::define_tool(
                    "extended",
                    &"x".repeat(self.description_bytes),
                    |_, _: serde_json::Value| async { Ok::<_, ToolError>("not called") },
                )?],
            }),
        })
    }
}

#[derive(Default)]
struct ManualModel {
    prepared: Mutex<Vec<ModelRequest>>,
    started: Arc<AtomicUsize>,
}

impl ModelClient for ManualModel {
    fn prepare(&self, request: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
        let tokens = ash_core::estimate_request_tokens(request.view());
        self.prepared.lock().unwrap().push(request.clone());
        Ok(PreparedModelRequest::with_estimate(
            test_estimate(tokens),
            move || self.stream(request.clone()),
        ))
    }

    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        assert_eq!(request.system.as_deref(), Some(COMPACTION_SYSTEM_PROMPT));
        self.started.fetch_add(1, Ordering::SeqCst);
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("handoff ".repeat(125))),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

fn history() -> ModelContext {
    let record = ContextRecord::new(ContextUpdate::Section {
        source: "extension".into(),
        key: "guidance".into(),
        text: Some("frozen instructions".into()),
    });
    let mut values = vec![record];
    for (source, text) in [("core", "fixed core"), ("profile", "fixed profile")] {
        values.push(ContextRecord::new(ContextUpdate::Section {
            source: source.into(),
            key: "guidance".into(),
            text: Some(text.into()),
        }));
    }
    let mut context =
        ModelContext::default().with_baseline(values.clone(), ash_core::render_system(&values));
    context.push(
        Input::user("task"),
        vec![Arc::new(ModelItem::Text("old evidence ".repeat(1600)))],
    );
    context
}

fn manual_runner(model: &ManualModel, description_bytes: usize) -> (Runner<'_>, TestReceiver) {
    let context = history();
    let agent = Agent::new(ash_core::ModelId::new("test"), vec![])
        .configure(&crate::AgentConfig::new(
            ash_core::ModelId::new("test"),
            Some(
                crate::Profile::parse(
                    "fixture",
                    "---\ndescription: Fixed compaction profile\n---\nfixed profile",
                )
                .unwrap(),
            ),
            Some("fixed core".into()),
        ))
        .unwrap()
        .with_max_context_tokens(8000)
        .with_extensions(vec![Arc::new(ExtensionTool { description_bytes })]);
    let (mut runner, receiver) = confirmation_runner(model, agent, context.clone());
    runner.state.compaction = Some(Arc::new(CompactionPlan {
        covered: ash_core::TurnCursor::EndOfTurn {
            turn_id: TurnId::new(),
        },
        execution: false,
        prefix: context,
    }));
    (runner, receiver)
}

async fn acknowledge(receiver: &mut TestReceiver) -> Vec<Part> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let TestEvent::Commit(commit) = receiver.recv().await.unwrap() {
                let parts = commit.parts.clone();
                commit.reply.send(Ok(commit.parts.into())).unwrap();
                return parts;
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn manual_compaction_includes_extension_schemas_in_candidate_admission() {
    for description_bytes in [30_000, 34_000] {
        let model = ManualModel::default();
        let (mut runner, mut receiver) = manual_runner(&model, description_bytes);
        let original = runner.state.context.clone();
        let original_plan = runner.state.compaction.clone().unwrap();
        let (result, parts) = tokio::join!(runner.compact_manual(), acknowledge(&mut receiver));
        assert!(
            result.is_err(),
            "oversized fixed tools must not be accepted"
        );
        assert!(matches!(
            parts.as_slice(),
            [Part {
                body: PartBody::Output(ash_core::ItemBody::Summary {
                    progress: ash_core::ItemSummary::Failed { .. }
                }),
                ..
            }]
        ));
        assert_eq!(runner.state.context, original);
        assert!(runner
            .state
            .capabilities
            .definitions(Caller::Model)
            .is_empty());
        assert!(Arc::ptr_eq(
            runner.state.compaction.as_ref().unwrap(),
            &original_plan
        ));
        let requests = model.prepared.lock().unwrap();
        let candidate = requests
            .iter()
            .find(|request| request.context.summary().is_some())
            .unwrap();
        assert_eq!(candidate.tools.len(), 1);
        assert_eq!(candidate.tools[0].name, "extended");
        assert!(ash_core::estimate_request_tokens(candidate.view()) > 8000 * 70 / 100);
        assert_eq!(model.started.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn manual_compaction_refreshes_dynamic_sections_but_keeps_fixed_definition_until_confirmation(
) {
    let model = ManualModel::default();
    let (mut runner, mut receiver) = manual_runner(&model, 64);
    let old = runner.state.context.clone();
    let candidate_system = {
        let compact = runner.compact_manual();
        tokio::pin!(compact);
        let commit = loop {
            tokio::select! {
                _ = &mut compact => panic!("candidate installed without confirmation"),
                event = receiver.recv() => if let TestEvent::Commit(commit) = event.unwrap() { break commit; },
            }
        };
        let [Part {
            body:
                PartBody::Output(ash_core::ItemBody::Summary {
                    progress: ash_core::ItemSummary::Finished { .. },
                }),
            ..
        }, Part {
            body: PartBody::Output(ash_core::ItemBody::ContextBaseline { values, system }),
            ..
        }] = commit.parts.as_slice()
        else {
            panic!("summary and refreshed baseline must share one confirmation");
        };
        assert!(system.contains("new external instructions"));
        assert!(!system.contains("frozen instructions"));
        for source in ["core", "profile"] {
            let before = old
                .effective_context()
                .into_updates()
                .into_iter()
                .find(|record| record.update.source() == source)
                .unwrap();
            assert!(
                values.contains(&before),
                "fixed {source} cannot be redefined by compaction"
            );
        }
        let system = system.clone();
        commit.reply.send(Ok(commit.parts.into())).unwrap();
        compact.await.unwrap();
        system
    };
    assert_eq!(
        runner.state.context.system(),
        Some(candidate_system.as_str())
    );
    assert_eq!(
        runner.state.capabilities.definitions(Caller::Model).len(),
        1
    );
    assert!(old.system().unwrap().contains("frozen instructions"));
    let requests = model.prepared.lock().unwrap();
    let candidate = requests
        .iter()
        .find(|request| request.context.summary().is_some())
        .unwrap();
    assert_eq!(
        candidate.tools,
        runner.state.capabilities.definitions(Caller::Model)
    );
    assert_eq!(candidate.system.as_deref(), Some(candidate_system.as_str()));
    assert_eq!(
        model.started.load(Ordering::SeqCst),
        1,
        "manual compaction does not start the continuation"
    );
}

#[tokio::test]
async fn rejected_manual_compaction_does_not_install_prepared_tools_or_context() {
    let model = ManualModel::default();
    let (mut runner, mut receiver) = manual_runner(&model, 64);
    let original = runner.state.context.clone();
    let refuse = async {
        loop {
            if let TestEvent::Commit(commit) = receiver.recv().await.unwrap() {
                assert!(matches!(
                    commit.parts[0].body,
                    PartBody::Output(ash_core::ItemBody::Summary {
                        progress: ash_core::ItemSummary::Finished { .. }
                    })
                ));
                commit
                    .reply
                    .send(Err(AppError::StorageUnavailable.into()))
                    .unwrap();
                break;
            }
        }
    };
    let (result, _) = tokio::join!(runner.compact_manual(), refuse);
    assert!(matches!(
        result,
        Err(AshError::App(AppError::StorageUnavailable))
    ));
    assert_eq!(runner.state.context, original);
    assert!(runner
        .state
        .capabilities
        .definitions(Caller::Model)
        .is_empty());
    assert_eq!(model.started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn compaction_cannot_adopt_a_changed_fixed_core_or_profile_definition() {
    for source in ["core", "profile"] {
        let model = ManualModel::default();
        let (mut runner, mut receiver) = manual_runner(&model, 64);
        let original = runner.state.context.clone();
        let config = crate::AgentConfig::new(
            ash_core::ModelId::new("test"),
            Some(
                crate::Profile::parse(
                    "fixture",
                    &format!(
                        "---\ndescription: Compaction profile\n---\n{}",
                        if source == "profile" {
                            "changed profile"
                        } else {
                            "fixed profile"
                        }
                    ),
                )
                .unwrap(),
            ),
            Some(
                if source == "core" {
                    "changed core"
                } else {
                    "fixed core"
                }
                .into(),
            ),
        );
        runner.agent = runner.agent.clone().configure(&config).unwrap();
        let result = runner.compact_manual().await;
        assert!(
            matches!(result, Err(AshError::Config(error)) if error.to_string().contains("fixed session prompt cannot change"))
        );
        assert!(
            receiver.try_recv().is_err(),
            "fixed definition failure must not confirm candidate parts"
        );
        assert_eq!(runner.state.context, original);
        assert!(runner
            .state
            .capabilities
            .definitions(Caller::Model)
            .is_empty());
        assert_eq!(model.started.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn failed_post_summary_observation_keeps_the_confirmed_context_tools_and_plan() {
    struct FailingSource(Arc<AtomicUsize>);
    #[async_trait::async_trait]
    impl Extension for FailingSource {
        fn id(&self) -> &str {
            "extension"
        }
        async fn prepare(&self, _: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
            if self.0.load(Ordering::SeqCst) > 0 {
                return Err(AshError::Config("post-summary observation failed".into()));
            }
            Ok(PrepareOutput {
                sections: vec![ContextUpdate::Section {
                    source: self.id().into(),
                    key: "guidance".into(),
                    text: Some("frozen instructions".into()),
                }],
                tools: None,
            })
        }
    }
    let model = ManualModel::default();
    let (mut runner, mut receiver) = manual_runner(&model, 64);
    runner.agent = runner
        .agent
        .clone()
        .with_extensions(vec![Arc::new(FailingSource(model.started.clone()))]);
    let original = runner.state.context.clone();
    let plan = runner.state.compaction.clone().unwrap();
    let (result, parts) = tokio::join!(runner.compact_manual(), acknowledge(&mut receiver));
    assert!(
        matches!(result, Err(AshError::Config(error)) if error.to_string()=="post-summary observation failed")
    );
    assert!(matches!(
        parts.as_slice(),
        [Part {
            body: PartBody::Output(ash_core::ItemBody::Summary {
                progress: ash_core::ItemSummary::Failed { .. }
            }),
            ..
        }]
    ));
    assert_eq!(runner.state.context, original);
    assert!(runner
        .state
        .capabilities
        .definitions(Caller::Model)
        .is_empty());
    assert!(Arc::ptr_eq(
        runner.state.compaction.as_ref().unwrap(),
        &plan
    ));
    assert_eq!(
        model.started.load(Ordering::SeqCst),
        1,
        "the failure is after the actual summary call, not before it"
    );
}
