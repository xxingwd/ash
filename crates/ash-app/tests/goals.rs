//! Public Goal facts are independent of scheduling and immutable execution history.
use ash_agent::{AgentConfig, Profile};
use ash_app::{
    App, AppConfig, CreateAgent, GoalAction, GoalRecord, GoalState, Models, OperationId,
};
use ash_core::{
    AppError, AshError, BranchId, ContextUpdate, Item, ItemBody, ItemId, ItemRef, ModelClient,
    ModelEvent, ModelId, ModelRequest, ModelStream, ProtocolError, Reference, SessionId,
    StopReason, ToolCallId, ToolProgress, Turn,
};
use futures::StreamExt;
use serde_json::json;
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Default)]
struct Model {
    requests: Mutex<Vec<ModelRequest>>,
    steps: Mutex<HashMap<SessionId, VecDeque<Vec<ModelEvent>>>>,
    holds: Mutex<HashMap<SessionId, Arc<Notify>>>,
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
            .unwrap_or_else(|| vec![ModelEvent::Text("confirmed fact".into())]);
        let hold = self.holds.lock().unwrap().remove(&session);
        self.requests.lock().unwrap().push(request);
        self.started.notify_one();
        Ok(Box::pin(
            futures::stream::once(async move {
                if let Some(hold) = hold {
                    hold.notified().await;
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
async fn open(data: &Path, model: Arc<Model>) -> App {
    let models = Models::from_config(serde_json::from_value(json!({
        "providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}
    })).unwrap()).unwrap().with_client("fixture/model", model).unwrap();
    App::open(
        AppConfig {
            data_dir: data.into(),
            ..Default::default()
        },
        Arc::new(models),
    )
    .await
    .unwrap()
}
async fn root(app: &App, directory: &Path) -> SessionId {
    let project = app.create_project(directory.into(), None).await.unwrap();
    let session = SessionId::new();
    let profile = Profile::parse("fixture", "---\ndescription: Goal consumer fixture\ntools: read_goal, update_goal\nskills: []\nmcp_servers: []\n---\nUse the supplied deterministic task.").unwrap();
    app.create_session_with_config(
        session,
        project.id,
        AgentConfig::new(ModelId::new("fixture/model"), Some(profile), None),
    )
    .await
    .unwrap();
    session
}
async fn submit(app: &App, session: SessionId) -> ItemId {
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let input = ItemId::new();
    app.followup(branch, input, "perform explicit user task".into(), None)
        .await
        .unwrap();
    input
}
async fn drain(app: &App, session: SessionId) {
    tokio::time::timeout(Duration::from_secs(5), app.drain(session))
        .await
        .unwrap()
        .unwrap();
}
async fn set(app: &App, session: SessionId, revision: u64, action: GoalAction) -> GoalRecord {
    app.update_goal(session, revision, action).await.unwrap()
}
fn create(content: &str) -> GoalAction {
    GoalAction::Create {
        content: content.into(),
    }
}
fn tool(name: &str, arguments: serde_json::Value) -> ModelEvent {
    ModelEvent::ToolCall {
        id: ToolCallId::new(),
        name: name.into(),
        arguments: arguments.to_string(),
    }
}
fn projection(request: &ModelRequest) -> Option<GoalRecord> {
    request
        .context
        .effective_context()
        .iter()
        .find_map(|record| match &record.update {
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
fn tool_results(
    history: &[(Turn, Vec<Item>)],
) -> Vec<(&str, &Result<ash_core::ToolOutput, String>)> {
    history
        .iter()
        .flat_map(|(_, items)| items)
        .filter_map(|part| match &part.body {
            ItemBody::Tool {
                name,
                progress: ToolProgress::Finished { result, .. },
                ..
            } => Some((name.as_str(), result)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn public_cas_normalizes_text_retains_same_edit_state_and_prevents_clear_aba() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session = root(&app, directory.path()).await;
    let before = app.session(session).await.unwrap();
    assert_eq!(
        app.goal(session).await.unwrap(),
        GoalRecord {
            session_id: session,
            revision: 0,
            goal: None,
            updated_by: None
        }
    );
    set(&app, session, 0, create("  deliver measurable work  ")).await;
    set(
        &app,
        session,
        1,
        GoalAction::Progress {
            progress: "  partial result  ".into(),
        },
    )
    .await;
    set(
        &app,
        session,
        2,
        GoalAction::Block {
            reason: "  awaiting review  ".into(),
        },
    )
    .await;
    let same = set(
        &app,
        session,
        3,
        GoalAction::Edit {
            content: "deliver measurable work".into(),
        },
    )
    .await;
    let goal = same.goal.unwrap();
    assert_eq!(goal.progress, "partial result");
    assert_eq!(
        goal.state,
        GoalState::Blocked {
            reason: "awaiting review".into()
        }
    );
    let edited = set(
        &app,
        session,
        4,
        GoalAction::Edit {
            content: "changed task".into(),
        },
    )
    .await;
    assert_eq!(edited.goal.as_ref().unwrap().progress, "");
    assert_eq!(edited.goal.unwrap().state, GoalState::Paused);
    let cleared = set(&app, session, 5, GoalAction::Clear {}).await;
    assert_eq!(cleared.revision, 6);
    assert!(cleared.goal.is_none());
    assert!(matches!(
        app.update_goal(session, 0, create("stale recreation"))
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        app.update_goal(session, 6, GoalAction::Clear {}).await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        app.update_goal(session, 6, create(" ")).await,
        Err(AshError::Config(_))
    ));
    assert!(matches!(
        app.update_goal(session, 6, create(&"x".repeat(16385)))
            .await,
        Err(AshError::App(AppError::PayloadTooLarge))
    ));
    assert_eq!(app.goal(session).await.unwrap(), cleared);
    assert_eq!(
        serde_json::to_value(app.session(session).await.unwrap()).unwrap(),
        serde_json::to_value(before).unwrap()
    );
    assert_eq!(model.calls(), 0);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn active_pause_clear_and_reopen_never_resume_stopped_queued_work() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let model = Arc::new(Model::default());
    let app = open(&data, model.clone()).await;
    let session = root(&app, directory.path()).await;
    let release = Arc::new(Notify::new());
    model.holds.lock().unwrap().insert(session, release);
    submit(&app, session).await;
    model.reached(1).await;
    submit(&app, session).await;
    app.stop(session).await.unwrap();
    let stopped = app.session(session).await.unwrap();
    assert_eq!(stopped.queued, 1);
    set(&app, session, 0, create("independent facts")).await;
    let active = set(&app, session, 1, GoalAction::Activate {}).await;
    assert_eq!(active.goal.unwrap().state, GoalState::Active);
    set(&app, session, 2, GoalAction::Pause {}).await;
    set(&app, session, 3, GoalAction::Clear {}).await;
    assert_eq!(app.goal(session).await.unwrap().revision, 4);
    assert_eq!(
        serde_json::to_value(app.session(session).await.unwrap()).unwrap(),
        serde_json::to_value(stopped).unwrap()
    );
    assert_eq!(model.calls(), 1);
    app.shutdown().await.unwrap();
    let app = open(&data, model.clone()).await;
    assert_eq!(app.goal(session).await.unwrap().revision, 4);
    let before = app.session(session).await.unwrap();
    assert_eq!(before.queued, 1);
    set(&app, session, 4, create("new independent goal")).await;
    set(&app, session, 5, GoalAction::Activate {}).await;
    assert_eq!(
        serde_json::to_value(app.session(session).await.unwrap()).unwrap(),
        serde_json::to_value(before).unwrap()
    );
    assert_eq!(model.calls(), 1);
    app.resume(session).await.unwrap();
    drain(&app, session).await;
    assert_eq!(model.calls(), 2, "only explicit Resume grants execution");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn root_claims_accept_confirmed_self_and_child_evidence_but_not_forged_or_unrelated_sources()
{
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session = root(&app, directory.path()).await;
    let input = submit(&app, session).await;
    drain(&app, session).await;
    let child = app
        .collaboration(session, input)
        .await
        .unwrap()
        .create(
            OperationId::new(),
            CreateAgent {
                name: "evidence producer".into(),
                input: "confirm a source fact".into(),
                profile: None,
                request_id: None,
            },
        )
        .await
        .unwrap();
    drain(&app, session).await;
    assert!(matches!(
        app.goal(child.agent_id).await,
        Err(AshError::App(AppError::Forbidden))
    ));
    assert!(matches!(
        app.update_goal(child.agent_id, 0, create("invalid child goal"))
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    set(&app, session, 0, create("root goal")).await;
    let history = app.export_history(child.agent_id).await.unwrap();
    let item = history.iter().flat_map(|(_, items)| items)
        .find(|item| matches!(&item.body, ItemBody::Message { source: ash_core::MessageSource::Assistant, content, .. } if content.iter().any(|value| matches!(value, ash_core::MessageContent::Text { .. }))))
        .unwrap();
    let target = ItemRef {
        session_id: child.agent_id,
        item_id: item.id,
        content_index: None,
    };
    let source = Reference::Item {
        target: target.clone(),
    };
    let complete = |evidence| GoalAction::Complete {
        claim: "unverified completion claim".into(),
        evidence,
    };
    let completed = set(
        &app,
        session,
        1,
        complete(vec![
            source.clone(),
            Reference::Item {
                target: ItemRef {
                    session_id: session,
                    item_id: input,
                    content_index: None,
                },
            },
        ]),
    )
    .await;
    assert!(matches!(
        completed.goal.unwrap().state,
        GoalState::Completed { .. }
    ));
    let unrelated = root(&app, directory.path()).await;
    for bad in [
        Reference::Item {
            target: ItemRef {
                session_id: session,
                ..target.clone()
            },
        },
        Reference::Item {
            target: ItemRef {
                session_id: unrelated,
                ..target.clone()
            },
        },
    ] {
        assert!(matches!(
            app.update_goal(session, 2, complete(vec![bad])).await,
            Err(AshError::App(AppError::Forbidden))
        ));
    }
    assert!(matches!(
        app.update_goal(
            session,
            2,
            complete(vec![Reference::Item {
                target: ItemRef {
                    item_id: ItemId::new(),
                    ..target
                }
            }])
        )
        .await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert_eq!(app.goal(session).await.unwrap().revision, 2);
    assert_eq!(model.calls(), 2);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn actual_goal_tools_attribute_the_caller_refresh_projection_and_clear_without_rewriting_history(
) {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session = root(&app, directory.path()).await;
    model.program(session, vec![
        vec![tool("update_goal", json!({"expected_revision":0,"action":{"kind":"create","content":"tool-owned facts"}}))],
        vec![tool("read_goal", json!({}))],
    ]);
    submit(&app, session).await;
    drain(&app, session).await;
    let record = app.goal(session).await.unwrap();
    let source = record.updated_by.as_ref().unwrap();
    let Reference::Invocation { target } = source else {
        panic!("goal update must retain invocation provenance")
    };
    assert_eq!(target.session_id, session);
    let confirmed = app.item(target.tool_item_id).await.unwrap();
    assert_eq!(confirmed.turn_id, target.turn_id);
    assert!(
        matches!(&confirmed.body, ItemBody::Tool { name, progress: ToolProgress::Finished { result: Ok(_), .. }, .. } if name == "update_goal")
    );
    let history = app.export_history(session).await.unwrap();
    let results = tool_results(&history);
    assert_eq!(results.len(), 2);
    assert!(results.iter().all(|(_, result)| result.is_ok()));
    let read: GoalRecord = serde_json::from_str(&results[1].1.as_ref().unwrap().text).unwrap();
    assert_eq!(read, record);
    {
        let requests = model.requests.lock().unwrap();
        assert!(projection(&requests[0]).is_none());
        assert_eq!(projection(&requests[1]), Some(record.clone()));
        assert_eq!(projection(&requests[2]), Some(record));
    }
    set(&app, session, 1, GoalAction::Clear {}).await;
    assert_eq!(app.export_history(session).await.unwrap(), history);
    submit(&app, session).await;
    drain(&app, session).await;
    assert!(projection(model.requests.lock().unwrap().last().unwrap()).is_none());
    let after = app.export_history(session).await.unwrap();
    assert!(
        history.iter().all(|old| after.contains(old)),
        "old Parts remain immutable facts"
    );
    assert!(after.iter().flat_map(|(_, items)| items).any(|part| matches!(&part.body, ItemBody::Context { update } if matches!(&update.update, ContextUpdate::Section { source, key, text: None } if source == "goal" && key == "current"))));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn copy_does_not_copy_goal_while_fork_keeps_session_goal_and_refreshes_old_projection() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session = root(&app, directory.path()).await;
    set(&app, session, 0, create("historical goal")).await;
    submit(&app, session).await;
    drain(&app, session).await;
    let history = app.export_history(session).await.unwrap();
    let copied = SessionId::new();
    app.copy_session(session, copied).await.unwrap();
    assert_eq!(app.goal(copied).await.unwrap().revision, 0);
    assert!(app.goal(copied).await.unwrap().goal.is_none());
    let current = app.session(session).await.unwrap();
    let branch = BranchId::new();
    app.fork(
        session,
        branch,
        Some(ash_core::TurnCursor::EndOfTurn {
            turn_id: history.last().unwrap().0.id,
        }),
        current.session.revision,
    )
    .await
    .unwrap();
    let latest = set(
        &app,
        session,
        1,
        GoalAction::Edit {
            content: "current session goal".into(),
        },
    )
    .await;
    assert_eq!(model.calls(), 1);
    submit(&app, copied).await;
    drain(&app, copied).await;
    assert!(
        projection(model.requests.lock().unwrap().last().unwrap()).is_none(),
        "copied historical Goal context is revoked on normal preparation"
    );
    submit(&app, session).await;
    drain(&app, session).await;
    assert_eq!(
        projection(model.requests.lock().unwrap().last().unwrap()),
        Some(latest)
    );
    assert_eq!(
        app.session(session)
            .await
            .unwrap()
            .session
            .selected_branch_id,
        branch
    );
    assert_eq!(model.calls(), 3);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn two_same_batch_writers_with_one_revision_have_one_winner_and_cannot_spoof_a_target() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let session = root(&app, directory.path()).await;
    let other = root(&app, directory.path()).await;
    model.program(session, vec![vec![
        tool("update_goal", json!({"expected_revision":0,"action":{"kind":"create","content":"first contender"}})),
        tool("update_goal", json!({"expected_revision":0,"action":{"kind":"create","content":"second contender"}})),
        tool("update_goal", json!({"session_id":other,"expected_revision":0,"action":{"kind":"create","content":"spoofed target"}})),
    ]]);
    submit(&app, session).await;
    drain(&app, session).await;
    let history = app.export_history(session).await.unwrap();
    let results = tool_results(&history);
    assert_eq!(results.len(), 3);
    assert_eq!(
        results.iter().filter(|(_, result)| result.is_ok()).count(),
        1
    );
    assert_eq!(
        results.iter().filter(|(_, result)| result.is_err()).count(),
        2
    );
    let record = app.goal(session).await.unwrap();
    assert_eq!(record.revision, 1);
    assert!(matches!(
        record.goal.unwrap().content.as_str(),
        "first contender" | "second contender"
    ));
    assert_eq!(app.goal(other).await.unwrap().revision, 0);
    assert_eq!(model.calls(), 2);
    app.shutdown().await.unwrap();
}
