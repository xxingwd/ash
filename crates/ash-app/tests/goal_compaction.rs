//! Compaction rebuilds Goal context from Store facts, never from summary prose.
use ash_agent::{AgentConfig, Profile};
use ash_app::{App, AppConfig, GoalAction, GoalRecord, Models};
use ash_core::{
    ContextRecord, ContextUpdate, Item, ItemBody, ItemId, ItemSummary, MessageSource, ModelClient,
    ModelEvent, ModelId, ModelRequest, ModelStream, ModelUsage, PreparedModelRequest,
    ProtocolError, SessionId, StopReason, Turn,
};
use futures::StreamExt;
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::sync::Notify;

struct Model {
    prepared: Mutex<Vec<ModelRequest>>,
    requests: Mutex<Vec<ModelRequest>>,
    normal_calls: AtomicUsize,
    answer_bytes: usize,
    recent_bytes: usize,
    fail_summary: AtomicBool,
    summary_started: Notify,
    summary_gate: Mutex<Option<Arc<Notify>>>,
}
impl Model {
    fn new(answer_bytes: usize, recent_bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            prepared: Mutex::new(vec![]),
            requests: Mutex::new(vec![]),
            normal_calls: AtomicUsize::new(0),
            answer_bytes,
            recent_bytes,
            fail_summary: AtomicBool::new(false),
            summary_started: Notify::new(),
            summary_gate: Mutex::new(None),
        })
    }
    fn hold_summary(&self) -> Arc<Notify> {
        let gate = Arc::new(Notify::new());
        *self.summary_gate.lock().unwrap() = Some(gate.clone());
        gate
    }
}
fn is_summary(request: &ModelRequest) -> bool {
    // The fixture root always selects both Goal tools; summary requests exclude
    // tools and carry their own fixed summary instructions.
    request.tools.is_empty()
}
impl ModelClient for Model {
    fn prepare(&self, request: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
        let tokens = ash_core::estimate_request_tokens(request.view());
        self.prepared.lock().unwrap().push(request.clone());
        Ok(PreparedModelRequest::with_estimate(
            ash_core::RequestEstimate {
                input_tokens: tokens,
                output_reserve: None,
                payload_bytes: None,
                version: ash_core::REQUEST_ESTIMATE_VERSION,
            },
            move || self.stream(request.clone()),
        ))
    }
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let summary = is_summary(&request);
        let tokens = ash_core::estimate_request_tokens(request.view()) as u64;
        let text = if summary && self.fail_summary.load(Ordering::SeqCst) {
            String::new()
        } else if summary {
            // Deliberately stale prose: the model must not be the Goal authority.
            "Summary still describes the OLD Goal; this is historical evidence.".into()
        } else {
            let bytes = match self.normal_calls.fetch_add(1, Ordering::SeqCst) {
                0 => self.answer_bytes,
                1 => self.recent_bytes,
                _ => 0,
            };
            if bytes == 0 {
                "ordinary confirmed answer".into()
            } else {
                "historical evidence ".repeat(bytes.div_ceil(20))
            }
        };
        let output_tokens = text.len().div_ceil(4) as u64;
        let gate = if summary {
            self.summary_gate.lock().unwrap().take()
        } else {
            None
        };
        self.requests.lock().unwrap().push(request);
        if summary {
            self.summary_started.notify_one();
        }
        Ok(Box::pin(
            futures::stream::once(async move {
                if let Some(gate) = gate {
                    gate.notified().await;
                }
                futures::stream::iter([
                    Ok(ModelEvent::Text(text)),
                    Ok(ModelEvent::Usage(ModelUsage {
                        input_tokens: Some(tokens),
                        output_tokens: Some(output_tokens),
                        complete: true,
                        ..Default::default()
                    })),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ])
            })
            .flatten(),
        ))
    }
}
async fn open(data: &Path, model: Arc<Model>) -> Arc<App> {
    let models = Models::from_config(serde_json::from_value(serde_json::json!({
        "providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":20000}}}}
    })).unwrap()).unwrap().with_client("fixture/model", model).unwrap();
    assert_eq!(models.context_window("fixture/model").unwrap(), 20_000);
    Arc::new(
        App::open(
            AppConfig {
                data_dir: data.into(),
                ..Default::default()
            },
            Arc::new(models),
        )
        .await
        .unwrap(),
    )
}
async fn root(app: &App, directory: &Path) -> SessionId {
    let project = app.create_project(directory.into(), None).await.unwrap();
    let id = SessionId::new();
    let profile = Profile::parse("fixture", "---\ndescription: Goal compaction fixture\ntools: read_goal, update_goal\nskills: []\nmcp_servers: []\n---\nUse the explicit task and current structured Goal facts.").unwrap();
    app.create_session_with_config(
        id,
        project.id,
        AgentConfig::new(ModelId::new("fixture/model"), Some(profile), None),
    )
    .await
    .unwrap();
    app.update_goal(
        id,
        0,
        GoalAction::Create {
            content: "OLD Goal".into(),
        },
    )
    .await
    .unwrap();
    app.update_goal(id, 1, GoalAction::Activate {})
        .await
        .unwrap();
    id
}
async fn submit(app: &App, session: SessionId, text: &str) -> ItemId {
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let id = ItemId::new();
    app.followup(branch, id, text.into(), None).await.unwrap();
    id
}
async fn drain(app: &App, session: SessionId) {
    tokio::time::timeout(Duration::from_secs(5), app.drain(session))
        .await
        .unwrap()
        .unwrap();
}
fn goal(values: &[ContextRecord]) -> Option<GoalRecord> {
    values.iter().find_map(|record| match &record.update {
        ContextUpdate::Section {
            source,
            key,
            text: Some(text),
        } if source == "goal" && key == "current" => {
            Some(serde_json::from_str(text.split_once('\n').unwrap().1).unwrap())
        }
        _ => None,
    })
}
fn baseline((_, items): &(Turn, Vec<Item>)) -> Option<GoalRecord> {
    let values = items
        .iter()
        .rev()
        .find_map(|item| match &item.body {
            ItemBody::ContextBaseline { values, .. } => Some(values),
            _ => None,
        })
        .expect("compaction must confirm a rebuilt context baseline");
    goal(values)
}
fn request_goal(request: &ModelRequest) -> Option<GoalRecord> {
    goal(&request.context.effective_context().into_updates())
}
fn finished_summary((_, items): &(Turn, Vec<Item>)) -> bool {
    items.iter().any(|item| {
        matches!(
            item.body,
            ItemBody::Summary {
                progress: ItemSummary::Finished { .. }
            }
        )
    })
}

#[tokio::test]
async fn manual_compaction_reprojects_current_goal_into_confirmed_baseline_without_rewriting_old_parts(
) {
    let directory = tempfile::tempdir().unwrap();
    let model = Model::new(5000, 0);
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session = root(&app, directory.path()).await;
    submit(&app, session, &"confirmed historical task ".repeat(200)).await;
    drain(&app, session).await;
    let before = app.export_history(session).await.unwrap();
    let old = app.goal(session).await.unwrap();
    let latest = app
        .update_goal(
            session,
            2,
            GoalAction::Edit {
                content: "NEW structured Goal".into(),
            },
        )
        .await
        .unwrap();
    let revision = app.session(session).await.unwrap().session.revision;
    tokio::time::timeout(Duration::from_secs(5), app.compact(session, revision))
        .await
        .unwrap()
        .unwrap();
    let history = app.export_history(session).await.unwrap();
    let summary = history.last().unwrap();
    assert!(finished_summary(summary));
    assert_eq!(
        baseline(summary),
        Some(latest.clone()),
        "a fresh baseline must observe current Goal facts, not frozen old context or summary prose"
    );
    assert!(
        before.iter().all(|message| history.contains(message)),
        "old confirmed Turns and Items must remain immutable"
    );
    assert_eq!(
        model.normal_calls.load(Ordering::SeqCst),
        1,
        "manual compaction never starts a continuation"
    );
    assert_eq!(model.requests.lock().unwrap().len(), 2);
    assert_eq!(request_goal(&model.requests.lock().unwrap()[0]), Some(old));
    assert_eq!(app.goal(session).await.unwrap(), latest);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn goal_changes_while_manual_summary_is_pending_are_reobserved_before_baseline_confirmation()
{
    for action in [
        GoalAction::Edit {
            content: "latest edited task".into(),
        },
        GoalAction::Block {
            reason: "waiting for an external dependency".into(),
        },
        GoalAction::Clear {},
        GoalAction::Complete {
            claim: "human completion claim, not verified".into(),
            evidence: vec![],
        },
    ] {
        let directory = tempfile::tempdir().unwrap();
        let model = Model::new(5000, 0);
        let app = open(&directory.path().join("data"), model.clone()).await;
        let session = root(&app, directory.path()).await;
        submit(&app, session, &"confirmed evidence ".repeat(300)).await;
        drain(&app, session).await;
        let before = app.export_history(session).await.unwrap();
        let gate = model.hold_summary();
        let revision = app.session(session).await.unwrap().session.revision;
        let compact_app = app.clone();
        let compact = tokio::spawn(async move { compact_app.compact(session, revision).await });
        tokio::time::timeout(Duration::from_secs(5), model.summary_started.notified())
            .await
            .unwrap();
        let latest = app.update_goal(session, 2, action).await.unwrap();
        gate.notify_one();
        tokio::time::timeout(Duration::from_secs(5), compact)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let history = app.export_history(session).await.unwrap();
        let summary = history.last().unwrap();
        assert!(finished_summary(summary));
        let expected = latest.goal.as_ref().map(|_| latest.clone());
        assert_eq!(
            baseline(summary),
            expected,
            "a summary wait is not a freeze of external Goal facts"
        );
        assert!(before.iter().all(|message| history.contains(message)));
        assert_eq!(app.goal(session).await.unwrap(), latest);
        assert!(app.goal_continuation(session).await.unwrap().is_none());
        assert_eq!(model.normal_calls.load(Ordering::SeqCst), 1);
        submit(&app, session, "explicit next user task").await;
        drain(&app, session).await;
        assert_eq!(
            request_goal(model.requests.lock().unwrap().last().unwrap()),
            expected
        );
        app.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn automatic_summary_reobserves_clear_and_manual_input_preempts_future_goal_rounds() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let model = Model::new(50_000, 14_000);
    let app = open(&data, model.clone()).await;
    let session = root(&app, directory.path()).await;
    submit(&app, session, &"confirmed historical task ".repeat(200)).await;
    drain(&app, session).await;
    // The earlier 50 KB prefix becomes compactable only after a second 14 KiB
    // exchange satisfies the raw recent-retention floor, without fake estimates.
    submit(&app, session, "recent confirmed task").await;
    drain(&app, session).await;
    let before = app.export_history(session).await.unwrap();
    let gate = model.hold_summary();
    app.arm_goal(
        session,
        2,
        ash_app::GoalPolicy {
            max_rounds: 2,
            max_stalled_rounds: 2,
            max_seconds: 60,
        },
    )
    .await
    .unwrap();
    if tokio::time::timeout(Duration::from_secs(5), model.summary_started.notified())
        .await
        .is_err()
    {
        let measured: Vec<_> = model
            .prepared
            .lock()
            .unwrap()
            .iter()
            .map(|request| {
                (
                    is_summary(request),
                    request.context.history().len(),
                    request.context.summary().is_some(),
                    ash_core::estimate_request_tokens(request.view()),
                )
            })
            .collect();
        panic!(
            "automatic summary was not requested: prepared={measured:?}, session={:?}, grant={:?}",
            app.session(session).await.unwrap(),
            app.goal_continuation(session).await.unwrap()
        );
    }
    let active = app.goal_continuation(session).await.unwrap().unwrap();
    assert_eq!(
        active.rounds_started, 1,
        "summary transport is inside one admitted Goal round"
    );
    assert!(active.in_flight.is_some());
    let cleared = app
        .update_goal(session, 2, GoalAction::Clear {})
        .await
        .unwrap();
    let human = submit(
        &app,
        session,
        "manual request has priority over future Goal rounds",
    )
    .await;
    gate.notify_one();
    drain(&app, session).await;
    let continuation = app.goal_continuation(session).await.unwrap().unwrap();
    assert_eq!(
        continuation.status,
        ash_app::GoalContinuationStatus::Disarmed {
            reason: ash_app::GoalDisarmReason::GoalChanged
        }
    );
    assert_eq!(continuation.rounds_started, 1);
    assert_eq!(continuation.in_flight, None);
    let requests = model.requests.lock().unwrap().clone();
    assert_eq!(
        requests
            .iter()
            .filter(|request| is_summary(request))
            .count(),
        1
    );
    let normal: Vec<_> = requests
        .iter()
        .filter(|request| !is_summary(request))
        .collect();
    assert_eq!(
        normal.len(),
        4,
        "seed exchanges, already-admitted Goal round, and manual input only"
    );
    assert!(
        normal[2].context.summary().is_some(),
        "the measured large prefix must actually be compacted"
    );
    assert_eq!(
        request_goal(normal[2]),
        None,
        "post-summary request cannot send stale prepared Goal context"
    );
    assert_eq!(request_goal(normal[3]), None);
    assert!(matches!(
        app.item(human).await.unwrap().body,
        ItemBody::Message {
            source: MessageSource::User,
            submission: Some(_),
            ..
        }
    ));
    let history = app.export_history(session).await.unwrap();
    assert!(before.iter().all(|message| history.contains(message)));
    let goal_inputs = history
        .iter()
        .flat_map(|(_, items)| items)
        .filter(|item| {
            matches!(
                item.body,
                ItemBody::Message {
                    source: MessageSource::Goal { .. },
                    ..
                }
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(goal_inputs.len(), 1);
    assert!(matches!(
        goal_inputs[0].body,
        ItemBody::Message {
            source: MessageSource::Goal { revision: 2 },
            submission: Some(_),
            ..
        }
    ));
    let summary_message = history
        .iter()
        .find(|message| finished_summary(message))
        .unwrap();
    assert_eq!(baseline(summary_message), None);
    assert_eq!(app.goal(session).await.unwrap(), cleared);
    assert_eq!(app.session(session).await.unwrap().queued, 0);
    app.shutdown().await.unwrap();
    let calls = model.requests.lock().unwrap().len();
    let reopened = open(&data, model.clone()).await;
    assert_eq!(reopened.goal(session).await.unwrap(), cleared);
    assert!(reopened.goal_continuation(session).await.unwrap().is_none());
    assert_eq!(
        model.requests.lock().unwrap().len(),
        calls,
        "reopen cannot reconstruct continuation authority from summaries"
    );
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn summary_transport_stays_inside_one_goal_round_and_never_converts_failure_into_completion()
{
    for fail_summary in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("data");
        let model = Model::new(50_000, 14_000);
        let app = open(&data, model.clone()).await;
        let session = root(&app, directory.path()).await;
        submit(&app, session, &"confirmed historical task ".repeat(200)).await;
        drain(&app, session).await;
        submit(&app, session, "recent confirmed task").await;
        drain(&app, session).await;
        let before = app.export_history(session).await.unwrap();
        let active = app.goal(session).await.unwrap();
        model.fail_summary.store(fail_summary, Ordering::SeqCst);
        app.arm_goal(
            session,
            active.revision,
            ash_app::GoalPolicy {
                max_rounds: 1,
                max_stalled_rounds: 1,
                max_seconds: 60,
            },
        )
        .await
        .unwrap();
        drain(&app, session).await;
        let grant = app.goal_continuation(session).await.unwrap().unwrap();
        let reason = if fail_summary {
            ash_app::GoalDisarmReason::ExecutionEnded
        } else {
            ash_app::GoalDisarmReason::NoProgress
        };
        assert_eq!(
            grant.status,
            ash_app::GoalContinuationStatus::Disarmed { reason }
        );
        assert_eq!(grant.rounds_started, 1);
        assert_eq!(grant.stalled_rounds, u16::from(!fail_summary));
        assert_eq!(grant.in_flight, None);
        assert_eq!(
            app.goal(session).await.unwrap(),
            active,
            "neither summary nor budget is authority to change Goal facts"
        );
        let history = app.export_history(session).await.unwrap();
        assert!(before.iter().all(|message| history.contains(message)));
        let goal_inputs = history
            .iter()
            .flat_map(|(_, items)| items)
            .filter(|item| {
                matches!(
                    &item.body,
                    ItemBody::Message {
                        source: MessageSource::Goal { .. },
                        ..
                    }
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(goal_inputs.len(), 1);
        assert!(
            matches!(goal_inputs[0].body,ItemBody::Message {source:MessageSource::Goal {revision},submission:Some(_),..} if revision==active.revision)
        );
        let requests = model.requests.lock().unwrap().clone();
        let summaries = requests
            .iter()
            .filter(|request| is_summary(request))
            .count();
        if fail_summary {
            assert_eq!(
                model.normal_calls.load(Ordering::SeqCst),
                2,
                "summary failure must not start a prepared normal continuation"
            );
            assert_eq!(
                summaries, 1,
                "an empty stopped summary is not a recoverable context-limit failure"
            );
            assert!(history
                .iter()
                .flat_map(|(_, items)| items)
                .any(|item| matches!(
                    item.body,
                    ItemBody::Summary {
                        progress: ItemSummary::Failed { .. }
                    }
                )));
            assert!(!history.iter().any(finished_summary));
        } else {
            assert_eq!(summaries, 1);
            assert_eq!(model.normal_calls.load(Ordering::SeqCst), 3);
            assert_eq!(request_goal(requests.last().unwrap()), Some(active.clone()));
            let summary = history
                .iter()
                .find(|message| finished_summary(message))
                .unwrap();
            assert_eq!(baseline(summary), Some(active.clone()));
        }
        app.shutdown().await.unwrap();
        let calls = model.requests.lock().unwrap().len();
        let app = open(&data, model.clone()).await;
        assert_eq!(app.goal(session).await.unwrap(), active);
        assert!(app.goal_continuation(session).await.unwrap().is_none());
        assert_eq!(model.requests.lock().unwrap().len(), calls);
        app.shutdown().await.unwrap();
    }
}
