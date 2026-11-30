use super::*;
use ash_core::{ContextRecord, ContextUpdate, ModelItem, PrepareBoundary};

fn fixed(source: &str, text: &str) -> ContextRecord {
    ContextUpdate::Section {
        source: source.into(),
        key: "guidance".into(),
        text: Some(text.into()),
    }
    .into()
}

fn definition(core: &str, profile: &str) -> Agent {
    Agent::new(ash_core::ModelId::new("test"), vec![])
        .configure(&crate::AgentConfig::new(
            ash_core::ModelId::new("test"),
            Some(crate::Profile::parse("fixture", &format!(
                "---\ndescription: Definition boundary fixture\ntools: ''\nskills: []\nmcp_servers: []\n---\n{profile}"
            )).unwrap()),
            Some(core.into()),
        ))
        .unwrap()
}

fn history() -> ModelContext {
    let values = vec![fixed("core", "old core"), fixed("profile", "old profile")];
    let mut context =
        ModelContext::default().with_baseline(values.clone(), ash_core::render_system(&values));
    context.push(
        Input::user("old request"),
        vec![
            Arc::new(ModelItem::Text("old confirmed evidence".into())),
            Arc::new(ModelItem::Context(fixed("profile", "old profile"))),
            Arc::new(ModelItem::Continuation(ash_core::Continuation {
                tools_hash: None,
                protocol: "test".into(),
                model: "test".into(),
                data: serde_json::json!({"old": "opaque continuation"}),
            })),
            Arc::new(ModelItem::ContinuationReset),
            Arc::new(ModelItem::ResponseEnd),
        ],
    );
    context.set_budget_checkpoint(Some(BudgetCheckpoint {
        version: ash_core::REQUEST_ESTIMATE_VERSION,
        scope: RequestScope {
            identity: "old".into(),
            prefix_len: 1,
            prefix_hash: "old".into(),
        },
        estimated_input: 10,
        observed_input: 12,
    }));
    context.with_current(Input::user("new explicit task"), vec![])
}

#[tokio::test]
async fn a_new_execution_definition_confirms_a_new_window_before_sending_and_preserves_old_facts() {
    let model = Scripted {
        responses: Mutex::new(VecDeque::from([vec![ModelEvent::Text(
            "new answer".into(),
        )]])),
        ..Default::default()
    };
    let old = history();
    let old_history = old.history().to_vec();
    let (mut runner, mut receiver) =
        confirmation_runner(&model, definition("new core", "new profile"), old.clone());
    {
        let prepare = runner.prepare(PrepareBoundary::Start);
        tokio::pin!(prepare);
        let baseline = loop {
            tokio::select! {
                result = &mut prepare => panic!("preparation completed before confirmation: {result:?}"),
                event = receiver.recv() => if let TestEvent::Commit(commit) = event.unwrap() {
                    break commit;
                },
            }
        };
        assert!(model.requests.lock().unwrap().is_empty());
        assert_eq!(baseline.parts.len(), 1);
        let PartBody::Output(ash_core::ItemBody::ContextBaseline { values, system }) =
            &baseline.parts[0].body
        else {
            panic!("definition changes must open a baseline, not append ordinary context updates");
        };
        assert!(values.contains(&fixed("core", "new core")));
        assert!(values.contains(&fixed("profile", "new profile")));
        assert!(system.contains("new core") && system.contains("new profile"));
        baseline.reply.send(Ok(baseline.parts.into())).unwrap();
        prepare.await.unwrap();
    }
    let (result, ()) = tokio::join!(runner.run_loop(), async {
        loop {
            if let Some(TestEvent::Commit(commit)) = receiver.recv().await {
                assert_eq!(model.requests.lock().unwrap().len(), 1);
                commit.reply.send(Ok(commit.parts.into())).unwrap();
                break;
            }
        }
    });
    assert_eq!(result.unwrap(), TurnResult::Stopped(StopReason::EndTurn));
    let requests = model.requests.lock().unwrap();
    let request = &requests[0];
    assert!(request.system.as_deref().unwrap().contains("new core"));
    assert!(request.system.as_deref().unwrap().contains("new profile"));
    assert!(!request.system.as_deref().unwrap().contains("old profile"));
    assert!(request.context.budget_checkpoint().is_none());
    assert_eq!(request.context.history()[0].0.text(), "old request");
    assert_eq!(
        request.context.history()[0].1,
        vec![
            Arc::new(ModelItem::Text("old confirmed evidence".into())),
            Arc::new(ModelItem::ResponseEnd),
        ]
    );
    assert_eq!(
        old.history(),
        old_history,
        "the source history must remain immutable"
    );
    assert!(old.budget_checkpoint().is_some());
    assert!(old.history()[0]
        .1
        .iter()
        .any(|item| matches!(item.as_ref(), ModelItem::Continuation(_))));
}

#[tokio::test]
async fn rejecting_the_new_definition_baseline_preserves_state_and_never_calls_the_model() {
    let model = Scripted::default();
    let old = history();
    let (mut runner, mut receiver) =
        confirmation_runner(&model, definition("new core", "new profile"), old.clone());
    let (result, ()) = tokio::join!(runner.prepare(PrepareBoundary::Start), async {
        loop {
            if let Some(TestEvent::Commit(commit)) = receiver.recv().await {
                assert!(matches!(
                    commit.parts.as_slice(),
                    [Part {
                        body: PartBody::Output(ash_core::ItemBody::ContextBaseline { .. }),
                        ..
                    }]
                ));
                assert!(model.requests.lock().unwrap().is_empty());
                commit
                    .reply
                    .send(Err(AppError::StorageUnavailable.into()))
                    .unwrap();
                break;
            }
        }
    });
    assert!(matches!(
        result,
        Err(AshError::App(AppError::StorageUnavailable))
    ));
    assert_eq!(runner.state.context, old);
    assert!(runner.confirmed_tail.is_none());
    assert!(runner.response_boundaries.is_empty());
    assert!(model.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn model_request_boundaries_still_reject_changed_core_and_profile_definitions() {
    let model = Scripted::default();
    for (core, profile) in [("new core", "old profile"), ("old core", "new profile")] {
        let old = history();
        let (runner, mut receiver) =
            confirmation_runner(&model, definition(core, profile), old.clone());
        assert!(
            matches!(runner.preparation(PrepareBoundary::ModelRequest).await,
            Err(AshError::Config(error)) if error.to_string() == "fixed session prompt cannot change")
        );
        assert_eq!(runner.state.context, old);
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }
    assert!(model.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn tool_batch_observations_cannot_change_either_fixed_prompt_source() {
    struct ObservedFixed(&'static str);
    #[async_trait::async_trait]
    impl ash_core::Extension for ObservedFixed {
        fn id(&self) -> &str {
            self.0
        }
        async fn prepare(
            &self,
            _: &ash_core::PrepareContext<'_>,
        ) -> Result<ash_core::PrepareOutput, AshError> {
            Ok(ash_core::PrepareOutput {
                sections: vec![fixed(self.0, "changed during tool batch").update],
                tools: None,
            })
        }
        async fn before_tools(
            &self,
            context: &ash_core::PrepareContext<'_>,
        ) -> Result<Option<ash_core::PrepareOutput>, AshError> {
            self.prepare(context).await.map(Some)
        }
    }
    let confirmed = history().effective_context();
    let cancellation = CancellationToken::new();
    let context = ash_core::PrepareContext {
        session_id: SessionId::new(),
        turn_id: TurnId::new(),
        working_directory: std::path::Path::new(""),
        cancellation: &cancellation,
        boundary: PrepareBoundary::ToolBatch,
    };
    for source in ["core", "profile"] {
        let extensions: Vec<Arc<dyn ash_core::Extension>> = vec![Arc::new(ObservedFixed(source))];
        assert!(
            matches!(crate::extension::observe(&extensions, &confirmed, &context).await,
            Err(AshError::Config(error)) if error.to_string() == "fixed session prompt cannot change")
        );
    }
}
