use super::*;
use ash_core::{
    ContextRecord, ContextUpdate, Extension, Item, PrepareContext, PrepareOutput, ToolContribution,
    ToolPolicy,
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
                policy: ToolPolicy::Always,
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
    started: AtomicUsize,
}

impl ModelClient for ManualModel {
    fn prepare(&self, request: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
        let tokens = ash_core::estimate_request_tokens(request.view());
        self.prepared.lock().unwrap().push(request.clone());
        Ok(PreparedModelRequest::new(Some(tokens), move || {
            self.stream(request.clone())
        }))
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
    let mut context = ModelContext::default()
        .with_baseline(vec![record.clone()], ash_core::render_system(&[record]));
    context.push(
        Input::user("task"),
        vec![Arc::new(Item::Text("old evidence ".repeat(1600)))],
    );
    context
}

fn manual_runner(model: &ManualModel, description_bytes: usize) -> (Runner<'_>, TestReceiver) {
    let context = history();
    let agent = Agent::new(ash_core::ModelId::new("test"), vec![])
        .with_max_context_tokens(8000)
        .with_extensions(vec![Arc::new(ExtensionTool { description_bytes })]);
    let (mut runner, receiver) = confirmation_runner(model, agent, context.clone());
    runner.state.compaction = Some(Arc::new(CompactionPlan {
        covered_through: MessageId::new(),
        covered_part: None,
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
                body: PartBody::Summary {
                    progress: SummaryProgress::Failed { .. }
                },
                ..
            }]
        ));
        assert_eq!(runner.state.context, original);
        assert!(runner.state.capabilities.definitions().is_empty());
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
async fn manual_compaction_keeps_frozen_instructions_and_installs_prepared_tools_after_confirmation(
) {
    let model = ManualModel::default();
    let (mut runner, mut receiver) = manual_runner(&model, 64);
    let frozen = runner.state.context.system().unwrap().to_owned();
    let (result, parts) = tokio::join!(runner.compact_manual(), acknowledge(&mut receiver));
    result.unwrap();
    assert_eq!(runner.state.context.system(), Some(frozen.as_str()));
    assert_eq!(runner.state.capabilities.definitions().len(), 1);
    assert!(
        matches!(parts.as_slice(), [Part { body: PartBody::Summary { progress: SummaryProgress::Finished { .. } }, .. }, Part { body: PartBody::ContextBaseline { system, .. }, .. }] if system == &frozen)
    );
    let requests = model.prepared.lock().unwrap();
    let candidate = requests
        .iter()
        .find(|request| request.context.summary().is_some())
        .unwrap();
    assert_eq!(candidate.tools, runner.state.capabilities.definitions());
    assert_eq!(candidate.system.as_deref(), Some(frozen.as_str()));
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
                    PartBody::Summary {
                        progress: SummaryProgress::Finished { .. }
                    }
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
    assert!(runner.state.capabilities.definitions().is_empty());
    assert_eq!(model.started.load(Ordering::SeqCst), 1);
}
