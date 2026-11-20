//! Explicit, bounded Goal continuation through the public App/Runtime surface.
//!
//! Active Goal facts never start work. Only `arm_goal` grants finite automatic
//! rounds, and every round must be claimed through the real Store/Scheduler.
use ash_agent::{AgentConfig, Profile};
use ash_app::{
    App, AppConfig, BotConfiguration, CreateAgent, CreateBot, GoalAction, GoalContinuation,
    GoalContinuationStatus, GoalDisarmReason, GoalPolicy, GoalRecord, GoalState, Models,
    OperationId, Scope,
};
use ash_core::{
    AppError, AshError, Item, ItemBody, ItemId, MessageSource, ModelClient, ModelEvent, ModelId,
    ModelRequest, ModelStream, ProtocolError, SessionId, StopReason, ToolCallId, Turn, TurnResult,
    TurnState,
};
use futures::StreamExt;
use serde_json::json;
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

/// Deterministic model: one scripted event vector per model request, with optional
/// per-call Notify gates so tests can hold real executions instead of sleeping.
#[derive(Default)]
struct Model {
    requests: Mutex<Vec<ModelRequest>>,
    steps: Mutex<HashMap<SessionId, VecDeque<Vec<ModelEvent>>>>,
    gates: Mutex<HashMap<SessionId, VecDeque<Option<Arc<Notify>>>>>,
    hold_next: Mutex<Option<Arc<Notify>>>,
    started: Notify,
}
impl ModelClient for Model {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let session = request.session_id.unwrap();
        let events = self
            .steps
            .lock()
            .unwrap()
            .get_mut(&session)
            .and_then(VecDeque::pop_front)
            .unwrap_or_default();
        let scheduled = self
            .gates
            .lock()
            .unwrap()
            .get_mut(&session)
            .and_then(VecDeque::pop_front);
        let gate = match scheduled {
            Some(gate) => gate,
            None => self.hold_next.lock().unwrap().take(),
        };
        self.requests.lock().unwrap().push(request);
        self.started.notify_one();
        Ok(Box::pin(
            futures::stream::once(async move {
                if let Some(gate) = gate {
                    gate.notified().await;
                }
                futures::stream::iter(
                    events
                        .into_iter()
                        .chain([ModelEvent::Stop(StopReason::EndTurn)])
                        .map(Ok),
                )
            })
            .flatten(),
        ))
    }
}
impl Model {
    fn program(&self, session: SessionId, steps: Vec<Vec<ModelEvent>>) {
        self.steps.lock().unwrap().insert(session, steps.into());
    }
    fn gate(&self, session: SessionId, gate: Option<Arc<Notify>>) {
        self.gates
            .lock()
            .unwrap()
            .entry(session)
            .or_default()
            .push_back(gate);
    }
    fn hold_next(&self) -> Arc<Notify> {
        let gate = Arc::new(Notify::new());
        *self.hold_next.lock().unwrap() = Some(gate.clone());
        gate
    }
    fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
    fn sessions(&self) -> Vec<SessionId> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| request.session_id.unwrap())
            .collect()
    }
    async fn reached(&self, count: usize) {
        while self.calls() < count {
            self.started.notified().await;
        }
    }
}

fn config(data: &Path) -> AppConfig {
    AppConfig {
        data_dir: data.into(),
        ..Default::default()
    }
}
async fn open(data: &Path, model: Arc<Model>) -> App {
    let models = Models::from_config(
        serde_json::from_value(json!({
            "providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}
        }))
        .unwrap(),
    )
    .unwrap()
    .with_client("fixture/model", model)
    .unwrap();
    App::open(config(data), Arc::new(models)).await.unwrap()
}
async fn root(app: &App, directory: &Path) -> SessionId {
    let project = app.create_project(directory.into(), None).await.unwrap();
    let session = SessionId::new();
    let profile = Profile::parse(
        "fixture",
        "---\ndescription: Goal continuation fixture\ntools: read_goal, update_goal\nskills: []\nmcp_servers: []\n---\nUse the supplied deterministic task.",
    )
    .unwrap();
    app.create_session_with_config(
        session,
        project.id,
        AgentConfig::new(ModelId::new("fixture/model"), Some(profile), None),
    )
    .await
    .unwrap();
    session
}
async fn set(app: &App, session: SessionId, revision: u64, action: GoalAction) -> GoalRecord {
    app.update_goal(session, revision, action).await.unwrap()
}
fn create(content: &str) -> GoalAction {
    GoalAction::Create {
        content: content.into(),
    }
}
async fn active_goal(app: &App, session: SessionId) -> GoalRecord {
    let created = set(app, session, 0, create("observable Goal")).await;
    set(app, session, created.revision, GoalAction::Activate {}).await
}
async fn followup(app: &App, session: SessionId, text: &str) -> ItemId {
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let input = ItemId::new();
    app.followup(branch, input, text.into(), None)
        .await
        .unwrap();
    input
}
async fn inject(app: &App, session: SessionId, text: &str) -> ItemId {
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let input = ItemId::new();
    app.inject(branch, input, text.into(), None).await.unwrap();
    input
}
fn tool(name: &str, arguments: serde_json::Value) -> ModelEvent {
    ModelEvent::ToolCall {
        id: ToolCallId::new(),
        name: name.into(),
        arguments: arguments.to_string(),
    }
}
fn progress(revision: u64, text: &str) -> ModelEvent {
    tool(
        "update_goal",
        json!({
            "expected_revision": revision,
            "action": {"kind": "progress", "progress": text}
        }),
    )
}
fn policy(max_rounds: u16, max_stalled_rounds: u16, max_seconds: u32) -> GoalPolicy {
    GoalPolicy {
        max_rounds,
        max_stalled_rounds,
        max_seconds,
    }
}
async fn continuation(app: &App, session: SessionId) -> GoalContinuation {
    app.goal_continuation(session)
        .await
        .unwrap()
        .expect("Goal continuation must be observable while the App is running")
}
fn assert_disarmed(continuation: &GoalContinuation, reason: GoalDisarmReason) {
    assert_eq!(
        continuation.status,
        GoalContinuationStatus::Disarmed { reason },
        "unexpected continuation: {continuation:?}"
    );
}
fn goal_origins(history: &[(Turn, Vec<Item>)]) -> Vec<u64> {
    history
        .iter()
        .flat_map(|(_, items)| items)
        .filter_map(|item| match &item.body {
            ItemBody::Message {
                source: MessageSource::Goal { revision },
                ..
            } => Some(*revision),
            _ => None,
        })
        .collect()
}
async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("fixture exceeded its deterministic completion bound")
}

async fn wait_idle(app: &App, session: SessionId) {
    let mut observer = app.observer().await.unwrap();
    app.subscribe(
        observer.id(),
        1,
        Scope::Session {
            session_id: session,
        },
    )
    .await
    .unwrap();
    within(async {
        loop {
            let view = app.session(session).await.unwrap();
            if view.active_turn_id.is_none() && view.queued == 0 {
                break;
            }
            assert!(
                observer.recv().await.is_some(),
                "observer closed before the Session became idle"
            );
        }
    })
    .await;
    app.release_observer(observer.id()).await.unwrap();
}

#[tokio::test]
async fn progress_rounds_reach_the_finite_round_limit_without_blocking_the_goal() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session = root(&app, directory.path()).await;
    let active = active_goal(&app, session).await;
    assert_eq!(active.revision, 2);
    assert!(app.goal_continuation(session).await.unwrap().is_none());
    assert_eq!(model.calls(), 0, "Active alone never starts work");

    model.program(
        session,
        vec![
            vec![progress(2, "round one")],
            vec![],
            vec![progress(3, "round two")],
            vec![],
            vec![progress(4, "must not run")],
            vec![],
        ],
    );
    let armed = app.arm_goal(session, 2, policy(2, 2, 60)).await.unwrap();
    assert_eq!(armed.status, GoalContinuationStatus::Armed);
    assert_eq!((armed.rounds_started, armed.stalled_rounds), (0, 0));
    assert_eq!(armed.in_flight, None);
    within(app.drain(session)).await.unwrap();

    let continuation = continuation(&app, session).await;
    assert_disarmed(&continuation, GoalDisarmReason::RoundLimit);
    assert_eq!(continuation.rounds_started, 2);
    assert_eq!(continuation.stalled_rounds, 0);
    assert_eq!(continuation.in_flight, None);
    assert_eq!(continuation.goal_revision, 4);
    assert_eq!(model.calls(), 4, "the third round must never be claimed");
    let goal = app.goal(session).await.unwrap();
    assert_eq!(goal.revision, 4);
    assert!(matches!(
        goal.goal.as_ref().unwrap().state,
        GoalState::Active
    ));
    assert_eq!(goal.goal.as_ref().unwrap().progress, "round two");
    assert_eq!(app.session(session).await.unwrap().queued, 0);
    assert_eq!(
        goal_origins(&app.export_history(session).await.unwrap()),
        vec![2, 3],
        "each automatic round carries the typed revision that authorized it"
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn one_stalled_round_disarms_without_changing_goal_state() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session = root(&app, directory.path()).await;
    active_goal(&app, session).await;

    app.arm_goal(session, 2, policy(4, 1, 60)).await.unwrap();
    within(app.drain(session)).await.unwrap();

    let continuation = continuation(&app, session).await;
    assert_disarmed(&continuation, GoalDisarmReason::NoProgress);
    assert_eq!(continuation.rounds_started, 1);
    assert_eq!(continuation.stalled_rounds, 1);
    assert_eq!(continuation.in_flight, None);
    assert_eq!(model.calls(), 1);
    let goal = app.goal(session).await.unwrap();
    assert_eq!(goal.revision, 2);
    assert!(matches!(
        goal.goal.as_ref().unwrap().state,
        GoalState::Active
    ));
    assert_eq!(goal.goal.as_ref().unwrap().progress, "");
    assert_eq!(app.session(session).await.unwrap().queued, 0);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_completion_revokes_the_grant_before_any_budget_overwrite() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session = root(&app, directory.path()).await;
    active_goal(&app, session).await;
    model.program(
        session,
        vec![
            vec![tool(
                "update_goal",
                json!({
                    "expected_revision": 2,
                    "action": {
                        "kind": "complete",
                        "claim": "fixture completion claim",
                        "evidence": []
                    }
                }),
            )],
            vec![],
        ],
    );

    app.arm_goal(session, 2, policy(1, 1, 60)).await.unwrap();
    within(app.drain(session)).await.unwrap();

    let continuation = continuation(&app, session).await;
    assert_disarmed(&continuation, GoalDisarmReason::GoalChanged);
    assert_eq!(continuation.rounds_started, 1);
    assert_eq!(continuation.in_flight, None);
    assert_eq!(model.calls(), 2);
    let goal = app.goal(session).await.unwrap();
    assert_eq!(goal.revision, 3);
    match goal.goal.as_ref().unwrap().state {
        GoalState::Completed { ref claim, .. } => {
            assert_eq!(claim, "fixture completion claim")
        }
        ref other => panic!("budget logic overwrote model completion: {other:?}"),
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn manual_queued_input_preempts_the_next_goal_round_and_keeps_user_origin() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session = root(&app, directory.path()).await;
    active_goal(&app, session).await;
    let release = Arc::new(Notify::new());
    model.gate(session, Some(release.clone()));

    app.arm_goal(session, 2, policy(2, 2, 60)).await.unwrap();
    within(model.reached(1)).await;
    let manual = followup(&app, session, "manual task").await;
    let continuation = continuation(&app, session).await;
    assert_disarmed(&continuation, GoalDisarmReason::Input);
    assert_eq!(continuation.rounds_started, 1);
    assert_eq!(
        continuation.in_flight,
        Some(continuation.in_flight.unwrap())
    );
    assert!(app.session(session).await.unwrap().queued > 0);

    release.notify_one();
    within(app.drain(session)).await.unwrap();

    assert_eq!(model.calls(), 2, "manual input runs, no second Goal round");
    let history = app.export_history(session).await.unwrap();
    assert_eq!(goal_origins(&history), vec![2]);
    let manual = history
        .iter()
        .flat_map(|(_, items)| items)
        .find(|item| item.id == manual)
        .unwrap();
    assert!(matches!(
        manual.body,
        ItemBody::Message {
            source: MessageSource::User,
            ..
        }
    ));
    let goal = app.goal(session).await.unwrap();
    assert_eq!(goal.revision, 2);
    assert!(matches!(
        goal.goal.as_ref().unwrap().state,
        GoalState::Active
    ));
    assert_eq!(app.session(session).await.unwrap().queued, 0);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn stop_revokes_the_future_round_without_cancelling_goal_facts() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session = root(&app, directory.path()).await;
    active_goal(&app, session).await;
    let release = Arc::new(Notify::new());
    model.gate(session, Some(release.clone()));

    app.arm_goal(session, 2, policy(2, 2, 60)).await.unwrap();
    within(model.reached(1)).await;
    app.stop(session).await.unwrap();
    let continuation = continuation(&app, session).await;
    assert_disarmed(&continuation, GoalDisarmReason::Stop);
    assert_eq!(continuation.rounds_started, 1);
    assert_eq!(
        continuation.in_flight, None,
        "Stop acknowledges only after execution cleanup"
    );

    release.notify_one();
    within(app.drain(session)).await.unwrap();

    assert_eq!(model.calls(), 1, "Stop leaves no queued follow-up round");
    assert_eq!(app.session(session).await.unwrap().queued, 0);
    let goal = app.goal(session).await.unwrap();
    assert_eq!(goal.revision, 2);
    assert!(matches!(
        goal.goal.as_ref().unwrap().state,
        GoalState::Active
    ));
    assert_eq!(
        goal_origins(&app.export_history(session).await.unwrap()),
        vec![2]
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn arm_waits_for_busy_children_and_does_not_charge_a_round_while_waiting() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session = root(&app, directory.path()).await;
    active_goal(&app, session).await;
    let source = inject(&app, session, "coordinate child work").await;
    let host = app.collaboration(session, source).await.unwrap();
    let child_release = model.hold_next();
    let child = host
        .create(
            OperationId::new(),
            CreateAgent {
                name: "held worker".into(),
                input: "child task".into(),
                profile: None,
                request_id: None,
            },
        )
        .await
        .unwrap()
        .agent_id;
    within(model.reached(1)).await;

    model.program(
        session,
        vec![vec![], vec![progress(2, "child work finished")], vec![]],
    );
    let armed = app.arm_goal(session, 2, policy(1, 1, 60)).await.unwrap();
    assert_eq!(armed.status, GoalContinuationStatus::Armed);
    assert_eq!(armed.rounds_started, 0);
    assert_eq!(
        model.calls(),
        1,
        "busy descendants do not consume a Goal round"
    );
    host.followup(
        OperationId::new(),
        child,
        ash_app::AgentTask {
            input: "queued child task".into(),
            request_id: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(app.session(child).await.unwrap().queued, 1);

    let child_branch = app.session(child).await.unwrap().session.selected_branch_id;
    let manual = inject(&app, child, "human intervention in a child").await;
    let revoked = continuation(&app, session).await;
    assert_disarmed(&revoked, GoalDisarmReason::Input);
    assert_eq!(
        revoked.rounds_started, 0,
        "child input revokes its root's waiting grant"
    );
    app.withdraw(child, manual).await.unwrap();
    assert_disarmed(&continuation(&app, session).await, GoalDisarmReason::Input);
    // A new explicit grant is separate from the withdrawn input. Exact replay
    // must not masquerade as a new intervention or revive the withdrawn input.
    app.arm_goal(session, 2, policy(1, 1, 60)).await.unwrap();
    app.inject(
        child_branch,
        manual,
        "human intervention in a child".into(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        continuation(&app, session).await.status,
        GoalContinuationStatus::Armed
    );
    assert!(matches!(
        app.turn(app.item(manual).await.unwrap().turn_id).await.unwrap().state,
        TurnState::Withdrawn { first_item, .. } if first_item == manual
    ));
    assert_eq!(app.session(child).await.unwrap().queued, 1);

    child_release.notify_one();
    wait_idle(&app, child).await;
    assert_eq!(continuation(&app, session).await.rounds_started, 0);
    assert!(
        app.session(session).await.unwrap().queued > 0,
        "child reports and the original Inject remain ahead of Goal admission"
    );
    // Resume explicitly receives the retained source/report inputs. Goal must
    // neither skip nor silently consume this ordinary queue to create its round.
    app.resume(session).await.unwrap();
    within(app.drain(session)).await.unwrap();

    let continuation = continuation(&app, session).await;
    assert_disarmed(&continuation, GoalDisarmReason::RoundLimit);
    assert_eq!(continuation.rounds_started, 1);
    assert_eq!(model.calls(), 5);
    assert_eq!(
        model.sessions(),
        vec![child, child, session, session, session],
        "the Goal round must wait for both the active and queued child work"
    );
    assert_eq!(app.session(child).await.unwrap().queued, 0);
    assert_eq!(
        app.session(child).await.unwrap().last_result,
        Some(TurnResult::Stopped(StopReason::EndTurn))
    );
    assert_eq!(
        goal_origins(&app.export_history(session).await.unwrap()),
        vec![2]
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn goal_edit_branch_and_restart_never_restart_automatic_work() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let model = Arc::new(Model::default());
    let app = open(&data, model.clone()).await;
    let session = root(&app, directory.path()).await;
    active_goal(&app, session).await;
    model.program(
        session,
        vec![vec![progress(2, "one")], vec![], vec![], vec![]],
    );
    let release = Arc::new(Notify::new());
    model.gate(session, None);
    model.gate(session, Some(release.clone()));

    app.arm_goal(session, 2, policy(2, 2, 60)).await.unwrap();
    within(model.reached(2)).await;
    let in_flight = continuation(&app, session).await;
    assert_eq!(in_flight.status, GoalContinuationStatus::Armed);
    assert_eq!(in_flight.goal_revision, 3);
    assert!(in_flight.in_flight.is_some());

    let edited = set(
        &app,
        session,
        3,
        GoalAction::Edit {
            content: "edited Goal".into(),
        },
    )
    .await;
    assert_eq!(edited.revision, 4);
    assert!(matches!(
        edited.goal.as_ref().unwrap().state,
        GoalState::Paused
    ));
    let disarmed = continuation(&app, session).await;
    assert_disarmed(&disarmed, GoalDisarmReason::GoalChanged);
    release.notify_one();
    within(app.drain(session)).await.unwrap();
    assert_eq!(model.calls(), 2, "the edited Goal starts no second round");
    assert_eq!(
        goal_origins(&app.export_history(session).await.unwrap()),
        vec![2]
    );

    let reactivated = set(&app, session, 4, GoalAction::Activate {}).await;
    assert_eq!(reactivated.revision, 5);
    let branch_release = Arc::new(Notify::new());
    model.gate(session, Some(branch_release.clone()));
    app.arm_goal(session, 5, policy(3, 3, 60)).await.unwrap();
    within(model.reached(3)).await;
    let view = app.session(session).await.unwrap();
    let (result, ()) = tokio::join!(
        app.fork(
            session,
            ash_core::BranchId::new(),
            None,
            view.session.revision
        ),
        async {
            branch_release.notify_one();
        }
    );
    result.unwrap();
    let branched = continuation(&app, session).await;
    assert_disarmed(&branched, GoalDisarmReason::Branch);
    within(app.drain(session)).await.unwrap();

    let copied = SessionId::new();
    app.copy_session(session, copied).await.unwrap();
    assert!(app.goal_continuation(copied).await.unwrap().is_none());
    assert_eq!(app.goal(copied).await.unwrap().revision, 0);
    let origins = goal_origins(&app.export_history(session).await.unwrap());
    let calls = model.calls();
    let goal = app.goal(session).await.unwrap();
    app.shutdown().await.unwrap();

    let app = open(&data, model.clone()).await;
    assert!(app.goal_continuation(session).await.unwrap().is_none());
    assert_eq!(app.goal(session).await.unwrap(), goal);
    assert!(matches!(
        goal.goal.as_ref().unwrap().state,
        GoalState::Active
    ));
    assert_eq!(
        model.calls(),
        calls,
        "restart never infers or resumes a grant"
    );
    assert_eq!(
        goal_origins(&app.export_history(session).await.unwrap()),
        origins
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn deadline_revokes_only_future_rounds_and_never_cancels_the_in_flight_one() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session = root(&app, directory.path()).await;
    active_goal(&app, session).await;
    let release = Arc::new(Notify::new());
    model.gate(session, Some(release.clone()));
    app.arm_goal(session, 2, policy(2, 2, 60)).await.unwrap();
    within(model.reached(1)).await;
    let running = continuation(&app, session).await;
    assert_eq!(running.status, GoalContinuationStatus::Armed);
    assert!(running.in_flight.is_some());

    // Pause only around explicit clock advancement: Store uses a real SQLite
    // thread, so awaiting its IO under paused time can auto-advance unrelated timers.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(30)).await;
    tokio::time::resume();
    let observed = continuation(&app, session).await;
    assert_eq!(
        observed.status,
        GoalContinuationStatus::Armed,
        "observing a grant must not renew its deadline"
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(30)).await;
    tokio::time::resume();
    let expired = continuation(&app, session).await;
    assert_disarmed(&expired, GoalDisarmReason::Deadline);
    assert_eq!(expired.rounds_started, 1);
    let view = app.session(session).await.unwrap();
    assert_eq!(view.active_turn_id, expired.in_flight);
    assert!(view.active_turn_id.is_some());
    assert!(
        !view.stopping,
        "expiry does not cancel the admitted execution"
    );
    assert!(matches!(
        app.arm_goal(session, 2, policy(2, 2, 60)).await,
        Err(AshError::App(AppError::Busy))
    ));

    release.notify_one();
    within(app.drain(session)).await.unwrap();
    let finished = continuation(&app, session).await;
    assert_disarmed(&finished, GoalDisarmReason::Deadline);
    assert_eq!(finished.in_flight, None);
    assert_eq!(model.calls(), 1, "deadline never starts another round");
    let goal = app.goal(session).await.unwrap();
    assert_eq!(goal.revision, 2);
    assert!(matches!(
        goal.goal.as_ref().unwrap().state,
        GoalState::Active
    ));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn arm_rejects_invalid_authority_and_external_same_content_progress() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session = root(&app, directory.path()).await;
    active_goal(&app, session).await;
    let valid = policy(2, 1, 60);
    for invalid in [
        policy(0, 1, 60),
        policy(17, 1, 60),
        policy(2, 0, 60),
        policy(2, 3, 60),
        policy(2, 1, 0),
        policy(2, 1, 3601),
    ] {
        assert!(matches!(
            app.arm_goal(session, 2, invalid).await,
            Err(AshError::Config(_))
        ));
    }
    assert!(matches!(
        app.arm_goal(session, 1, valid).await,
        Err(AshError::App(AppError::Conflict))
    ));
    let paused = set(&app, session, 2, GoalAction::Pause {}).await;
    assert!(matches!(
        app.arm_goal(session, paused.revision, valid).await,
        Err(AshError::App(AppError::Conflict))
    ));
    set(&app, session, paused.revision, GoalAction::Activate {}).await;

    app.stop(session).await.unwrap();
    assert!(matches!(
        app.arm_goal(session, 4, valid).await,
        Err(AshError::App(AppError::Busy))
    ));
    app.resume(session).await.unwrap();
    let initial_release = Arc::new(Notify::new());
    model.gate(session, Some(initial_release.clone()));
    app.arm_goal(session, 4, valid).await.unwrap();
    within(model.reached(1)).await;
    assert!(matches!(
        app.arm_goal(session, 4, valid).await,
        Err(AshError::App(AppError::Busy))
    ));
    let explicit = app.disarm_goal(session).await.unwrap().unwrap();
    assert_disarmed(&explicit, GoalDisarmReason::Explicit);
    initial_release.notify_one();
    within(app.drain(session)).await.unwrap();

    let project = app.session(session).await.unwrap().session.project_id;
    let bot = app
        .create_bot(CreateBot {
            id: SessionId::new(),
            config: BotConfiguration {
                name: "goal bot".into(),
                model: Some("fixture/model".into()),
                profile: ash_app::BotProfile::builtin().unwrap(),
                allowed_projects: vec![project],
                enabled: true,
            },
        })
        .await
        .unwrap()
        .session
        .session
        .id;
    assert!(matches!(
        app.arm_goal(bot, 0, valid).await,
        Err(AshError::App(AppError::Forbidden))
    ));
    let source = inject(&app, session, "coordinate child").await;
    let child = app
        .collaboration(session, source)
        .await
        .unwrap()
        .create(
            OperationId::new(),
            CreateAgent {
                name: "child".into(),
                input: "child task".into(),
                profile: None,
                request_id: None,
            },
        )
        .await
        .unwrap()
        .agent_id;
    assert!(matches!(
        app.arm_goal(child, 0, valid).await,
        Err(AshError::App(AppError::Forbidden))
    ));

    wait_idle(&app, child).await;
    app.resume(session).await.unwrap();
    within(app.drain(session)).await.unwrap();
    let progressed = set(
        &app,
        session,
        4,
        GoalAction::Progress {
            progress: "stable".into(),
        },
    )
    .await;
    let base = model.calls();
    let release = Arc::new(Notify::new());
    model.gate(session, None);
    model.gate(session, Some(release.clone()));
    app.arm_goal(session, progressed.revision, policy(3, 3, 60))
        .await
        .unwrap();
    within(model.reached(base + 2)).await;
    let running = continuation(&app, session).await;
    assert_eq!(running.status, GoalContinuationStatus::Armed);
    assert_eq!(running.rounds_started, 2);
    assert_eq!(running.goal_revision, 5);
    assert!(running.in_flight.is_some());

    let same = set(
        &app,
        session,
        running.goal_revision,
        GoalAction::Progress {
            progress: "stable".into(),
        },
    )
    .await;
    assert_eq!(same.revision, 6);
    let revoked = continuation(&app, session).await;
    assert_disarmed(&revoked, GoalDisarmReason::GoalChanged);
    assert_eq!(revoked.goal_revision, 5);
    assert_eq!(revoked.rounds_started, 2);
    assert!(revoked.in_flight.is_some());
    assert!(matches!(
        app.arm_goal(session, same.revision, valid).await,
        Err(AshError::App(AppError::Busy))
    ));

    release.notify_one();
    within(app.drain(session)).await.unwrap();
    assert_eq!(model.calls(), base + 2);
    let goal = app.goal(session).await.unwrap();
    assert_eq!(goal.revision, 6);
    assert!(matches!(
        goal.goal.as_ref().unwrap().state,
        GoalState::Active
    ));
    assert_eq!(goal.goal.as_ref().unwrap().progress, "stable");
    app.shutdown().await.unwrap();
}
