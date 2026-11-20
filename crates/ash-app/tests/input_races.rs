//! Deterministic public-consumer witnesses for input-operation winner order.
use ash_agent::{AgentConfig, Profile};
use ash_app::{App, AppConfig, Harness, Models};
use ash_core::{
    define_tool, AppError, AshError, BranchId, Extension, InputMode, Item, ItemBody, ItemId,
    ModelClient, ModelEvent, ModelId, ModelRequest, ModelStream, PrepareBoundary, PrepareContext,
    PrepareOutput, ProtocolError, SessionId, StopReason, ToolCallId, TurnId, TurnResult, TurnState,
};
use futures::StreamExt;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Default)]
struct BoundaryModel {
    requests: Mutex<Vec<ModelRequest>>,
    started: Notify,
    first: Arc<Notify>,
    second: Arc<Notify>,
    continue_after_tool: bool,
}

impl ModelClient for BoundaryModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let mut requests = self.requests.lock().unwrap();
        let index = requests.len();
        let (gate, event) = match index {
            0 => (
                self.first.clone(),
                if self.continue_after_tool {
                    ModelEvent::ToolCall {
                        id: ToolCallId::new(),
                        name: "boundary".into(),
                        arguments: "{}".into(),
                    }
                } else {
                    ModelEvent::Text("finished the original task".into())
                },
            ),
            1 => (
                self.second.clone(),
                ModelEvent::Text("received input".into()),
            ),
            _ => panic!("an input operation unexpectedly started another model request"),
        };
        requests.push(request);
        self.started.notify_one();
        Ok(Box::pin(
            futures::stream::once(async move {
                gate.notified().await;
                Ok(event)
            })
            .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                StopReason::EndTurn,
            ))])),
        ))
    }
}

impl BoundaryModel {
    fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    async fn reached(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.calls() < count {
                self.started.notified().await;
            }
        })
        .await
        .unwrap();
    }
}

struct ReservationGate {
    model: Arc<BoundaryModel>,
    entered: Notify,
    release: Notify,
}

#[async_trait::async_trait]
impl Extension for ReservationGate {
    fn id(&self) -> &str {
        "consumer-reservation-gate"
    }

    async fn prepare(&self, context: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        // After the first tool response, Runner reserves received input before
        // this public preparation hook. Hold it before receipt confirmation.
        if matches!(context.boundary, PrepareBoundary::ModelRequest) && self.model.calls() == 1 {
            self.entered.notify_one();
            self.release.notified().await;
        }
        Ok(PrepareOutput {
            sections: vec![],
            tools: None,
        })
    }
}

struct Fixture {
    _directory: tempfile::TempDir,
    app: App,
    model: Arc<BoundaryModel>,
    reservation: Arc<ReservationGate>,
    session: SessionId,
    branch: BranchId,
    execution: TurnId,
}

async fn fixture(continue_after_tool: bool) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(BoundaryModel {
        continue_after_tool,
        ..Default::default()
    });
    let reservation = Arc::new(ReservationGate {
        model: model.clone(),
        entered: Notify::new(),
        release: Notify::new(),
    });
    let models = Models::from_config(serde_json::from_value(serde_json::json!({
        "providers": {"fixture": {"models": {"model": {"protocol": "openai", "context_window": 200000}}}}
    })).unwrap()).unwrap().with_client("fixture/model", model.clone()).unwrap();
    let boundary = define_tool(
        "boundary",
        "Reach the next receiving boundary",
        |_, _: serde_json::Value| async { Ok("continue") },
    )
    .unwrap();
    let harness = Harness::custom(
        vec![boundary],
        if continue_after_tool {
            vec![reservation.clone() as Arc<dyn Extension>]
        } else {
            vec![]
        },
    );
    let app = App::open_with_harness(
        AppConfig {
            data_dir: directory.path().join("data"),
            ..Default::default()
        },
        Arc::new(models),
        harness,
    )
    .await
    .unwrap();
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let session = SessionId::new();
    let definition = AgentConfig::new(ModelId::new("fixture/model"), Some(Profile::parse("fixture", "---\ndescription: Explicit input-race fixture\ntools: boundary\nskills: []\nmcp_servers: []\n---\nPerform the supplied deterministic task.").unwrap()), None);
    app.create_session_with_config(session, project.id, definition)
        .await
        .unwrap();
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    app.followup(branch, ItemId::new(), "original task".into(), None)
        .await
        .unwrap();
    model.reached(1).await;
    let execution = app.session(session).await.unwrap().active_turn_id.unwrap();
    Fixture {
        _directory: directory,
        app,
        model,
        reservation,
        session,
        branch,
        execution,
    }
}

fn assert_original_mode(item: &Item, mode: InputMode) {
    assert!(matches!(&item.body, ItemBody::Message {
        submission: Some(submission), ..
    } if submission.original_mode == mode));
}

async fn assert_pending(app: &App, input: ItemId) {
    let item = app.item(input).await.unwrap();
    assert!(matches!(app.turn(item.turn_id).await.unwrap().state,
        TurnState::Pending { first_item } if first_item == input));
}

async fn drain(fixture: &Fixture) {
    tokio::time::timeout(Duration::from_secs(5), fixture.app.drain(fixture.session))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn withdrawal_wins_before_promotion_and_never_starts_the_withdrawn_task() {
    let fixture = fixture(false).await;
    let input = ItemId::new();
    fixture
        .app
        .followup(
            fixture.branch,
            input,
            "withdraw this queued task".into(),
            None,
        )
        .await
        .unwrap();
    fixture.app.withdraw(fixture.session, input).await.unwrap();
    assert!(matches!(
        fixture
            .app
            .promote_input(fixture.branch, input, fixture.execution)
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    let withdrawn = fixture.app.item(input).await.unwrap();
    assert!(
        matches!(fixture.app.turn(withdrawn.turn_id).await.unwrap().state,
        TurnState::Withdrawn { first_item, .. } if first_item == input)
    );
    assert_original_mode(&withdrawn, InputMode::Followup);
    fixture.model.first.notify_one();
    drain(&fixture).await;
    assert_eq!(fixture.model.calls(), 1);
    assert_eq!(
        fixture.app.session(fixture.session).await.unwrap().queued,
        0
    );
    assert_eq!(
        fixture
            .app
            .session(fixture.session)
            .await
            .unwrap()
            .last_result,
        Some(TurnResult::Stopped(StopReason::EndTurn))
    );
    assert!(!fixture
        .app
        .export_history(fixture.session)
        .await
        .unwrap()
        .iter()
        .flat_map(|(_, items)| items)
        .any(|item| item.id == input));
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn promotion_replay_reservation_and_consumption_have_one_canonical_receipt() {
    let fixture = fixture(true).await;
    let input = ItemId::new();
    fixture
        .app
        .followup(
            fixture.branch,
            input,
            "apply to this execution".into(),
            None,
        )
        .await
        .unwrap();
    fixture
        .app
        .promote_input(fixture.branch, input, fixture.execution)
        .await
        .unwrap();
    let revision = fixture
        .app
        .session(fixture.session)
        .await
        .unwrap()
        .session
        .revision;
    fixture
        .app
        .promote_input(fixture.branch, input, fixture.execution)
        .await
        .unwrap();
    assert_eq!(
        fixture
            .app
            .session(fixture.session)
            .await
            .unwrap()
            .session
            .revision,
        revision
    );
    // A retry uses the original submission mode, not the temporary effective mode.
    fixture
        .app
        .followup(
            fixture.branch,
            input,
            "apply to this execution".into(),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        fixture
            .app
            .steer(
                fixture.branch,
                input,
                "apply to this execution".into(),
                None
            )
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    // Promotion is an execution-local pin; the canonical submission remains Followup.
    assert_original_mode(&fixture.app.item(input).await.unwrap(), InputMode::Followup);

    fixture.model.first.notify_one();
    tokio::time::timeout(
        Duration::from_secs(5),
        fixture.reservation.entered.notified(),
    )
    .await
    .unwrap();
    assert_pending(&fixture.app, input).await;
    assert!(matches!(
        fixture.app.withdraw(fixture.session, input).await,
        Err(AshError::App(AppError::Busy))
    ));
    assert!(matches!(
        fixture
            .app
            .promote_input(fixture.branch, input, fixture.execution)
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert_eq!(fixture.model.calls(), 1);
    fixture.reservation.release.notify_one();
    fixture.model.reached(2).await;
    let consumed = fixture.app.item(input).await.unwrap();
    assert_eq!(consumed.session_id, fixture.session);
    assert_eq!(consumed.turn_id, fixture.execution);
    assert_original_mode(&consumed, InputMode::Followup);
    assert!(
        matches!(fixture.app.turn(fixture.execution).await.unwrap().state,
        TurnState::Running { consumed_through: Some(id), .. } if id == input)
    );
    assert!(matches!(
        fixture
            .app
            .promote_input(fixture.branch, input, fixture.execution)
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        fixture.app.withdraw(fixture.session, input).await,
        Err(AshError::App(AppError::Busy))
    ));
    fixture
        .app
        .followup(
            fixture.branch,
            input,
            "apply to this execution".into(),
            None,
        )
        .await
        .unwrap();
    {
        let requests = fixture.model.requests.lock().unwrap();
        let inputs = requests[1].context.current().unwrap().1.iter().filter(|item|
            matches!(item.as_ref(), ash_core::ModelItem::Input(input) if input.text() == "apply to this execution")).count();
        assert_eq!(
            inputs, 1,
            "the live model projection must include one canonical input"
        );
    }
    fixture.model.second.notify_one();
    drain(&fixture).await;
    let history = fixture.app.export_history(fixture.session).await.unwrap();
    let occurrences = history
        .iter()
        .flat_map(|(turn, items)| items.iter().map(move |item| (turn, item)))
        .filter(|(_, item)| item.id == input)
        .collect::<Vec<_>>();
    assert_eq!(occurrences.len(), 1);
    assert_eq!(occurrences[0].0.id, fixture.execution);
    assert_eq!(occurrences[0].1, consumed.as_ref());
    assert_eq!(fixture.model.calls(), 2);
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn stop_wins_on_either_side_of_promotion_without_implicitly_resuming_pending_work() {
    for promote_before_stop in [false, true] {
        let fixture = fixture(false).await;
        let input = ItemId::new();
        fixture
            .app
            .followup(
                fixture.branch,
                input,
                "queued task survives Stop".into(),
                None,
            )
            .await
            .unwrap();
        if promote_before_stop {
            fixture
                .app
                .promote_input(fixture.branch, input, fixture.execution)
                .await
                .unwrap();
            assert_original_mode(&fixture.app.item(input).await.unwrap(), InputMode::Followup);
        }
        fixture.app.stop(fixture.session).await.unwrap();
        drain(&fixture).await;
        assert!(matches!(
            fixture
                .app
                .promote_input(fixture.branch, input, fixture.execution)
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        let pending = fixture.app.item(input).await.unwrap();
        assert_pending(&fixture.app, input).await;
        assert_original_mode(&pending, InputMode::Followup);
        fixture
            .app
            .followup(
                fixture.branch,
                input,
                "queued task survives Stop".into(),
                None,
            )
            .await
            .unwrap();
        drain(&fixture).await;
        let stopped = fixture.app.session(fixture.session).await.unwrap();
        assert!(!stopped.dispatch_enabled);
        assert_eq!(stopped.queued, 1);
        assert_eq!(stopped.last_result, Some(TurnResult::Cancelled));
        assert_eq!(fixture.model.calls(), 1);
        fixture.app.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn an_incorrect_execution_cannot_mutate_or_reserve_another_executions_followup() {
    let fixture = fixture(false).await;
    let input = ItemId::new();
    fixture
        .app
        .followup(fixture.branch, input, "queued task".into(), None)
        .await
        .unwrap();
    let revision = fixture
        .app
        .session(fixture.session)
        .await
        .unwrap()
        .session
        .revision;
    assert!(matches!(
        fixture
            .app
            .promote_input(fixture.branch, input, TurnId::new())
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert_eq!(
        fixture
            .app
            .session(fixture.session)
            .await
            .unwrap()
            .session
            .revision,
        revision
    );
    assert_original_mode(&fixture.app.item(input).await.unwrap(), InputMode::Followup);
    assert_pending(&fixture.app, input).await;
    fixture
        .app
        .promote_input(fixture.branch, input, fixture.execution)
        .await
        .unwrap();
    // Promotion is an execution-local pin; the canonical submission remains Followup.
    assert_original_mode(&fixture.app.item(input).await.unwrap(), InputMode::Followup);
    // Promotion has not reserved the input yet: withdrawal can still win.
    fixture.app.withdraw(fixture.session, input).await.unwrap();
    let withdrawn = fixture.app.item(input).await.unwrap();
    assert!(
        matches!(fixture.app.turn(withdrawn.turn_id).await.unwrap().state,
        TurnState::Withdrawn { first_item, .. } if first_item == input)
    );
    assert_original_mode(&withdrawn, InputMode::Followup);
    fixture.model.first.notify_one();
    drain(&fixture).await;
    assert_eq!(fixture.model.calls(), 1);
    fixture.app.shutdown().await.unwrap();
}
