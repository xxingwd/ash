use crate::{
    AgentTask, App, AppConfig, BotConfiguration, BotView, ChannelInput, ChannelTransport,
    CreateAgent, CreateBot, Models, OperationId,
};
use ash_core::{
    AppError, AshError, ContextUpdate, ItemBody, ItemId, ModelClient, ModelEvent, ModelRequest,
    ModelStream, ProjectId, ProtocolError, SessionId, StopReason, ToolCallId, ToolProgress,
    TurnResult, TurnState,
};
use futures::StreamExt;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

type Program = VecDeque<(&'static str, Value)>;
#[derive(Default)]
struct Model {
    requests: Mutex<Vec<ModelRequest>>,
    programs: Mutex<HashMap<SessionId, Program>>,
    holds: Mutex<HashMap<SessionId, Arc<Notify>>>,
    started: Notify,
}
impl ModelClient for Model {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let session = request.session_id.unwrap();
        let event = self
            .programs
            .lock()
            .unwrap()
            .get_mut(&session)
            .and_then(VecDeque::pop_front)
            .map_or_else(
                || ModelEvent::Text("finished".into()),
                |(name, arguments)| ModelEvent::ToolCall {
                    id: ToolCallId::new(),
                    name: name.into(),
                    arguments: arguments.to_string(),
                },
            );
        let gate = self.holds.lock().unwrap().get(&session).cloned();
        self.requests.lock().unwrap().push(request);
        self.started.notify_one();
        Ok(Box::pin(
            futures::stream::once(async move {
                if let Some(gate) = gate {
                    gate.notified().await;
                }
                Ok(event)
            })
            .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                StopReason::EndTurn,
            ))])),
        ))
    }
}
impl Model {
    fn calls(&self, session: SessionId) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.session_id == Some(session))
            .count()
    }
    async fn reached(&self, session: SessionId, calls: usize) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while self.calls(session) < calls {
                self.started.notified().await;
            }
        })
        .await
        .unwrap();
    }
}
fn configuration(allowed_projects: Vec<ProjectId>) -> BotConfiguration {
    BotConfiguration {
        name: "General assistant".into(),
        model: None,
        profile: crate::BotProfile::builtin().unwrap(),
        allowed_projects,
        enabled: true,
    }
}
async fn open(data: &Path, model: Arc<Model>) -> App {
    let models = Models::from_config(serde_json::from_value(json!({"providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}})).unwrap()).unwrap().with_client("fixture/model", model).unwrap();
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
async fn bot(app: &App, grants: Vec<ProjectId>) -> BotView {
    app.create_bot(CreateBot {
        id: SessionId::new(),
        config: configuration(grants),
    })
    .await
    .unwrap()
}
async fn drain(app: &App, root: SessionId) {
    tokio::time::timeout(Duration::from_secs(10), app.drain(root))
        .await
        .unwrap()
        .unwrap();
}
fn private_account(owner: SessionId) -> crate::BotAutoAccount {
    crate::BotAutoAccount {
        bot_id: owner,
        transport: ChannelTransport::Qq {
            app_id: "workspace-test".into(),
        },
    }
}
async fn receive(app: &App, owner: SessionId, external_id: &str, text: &str) -> ItemId {
    let account = private_account(owner);
    let version = app
        .channel_credential_versions()
        .await
        .unwrap()
        .remove(&account.transport.account_id().unwrap());
    app.receive_from_account(
        account,
        version,
        ChannelInput {
            external_id: external_id.into(),
            conversation: "c2c:trusted".into(),
            sender: "trusted".into(),
            reply_context: None,
            input: text.into(),
        },
        "Trusted".into(),
    )
    .await
    .unwrap()
    .unwrap()
    .input_item_id
}
async fn source(app: &App, owner: SessionId) -> (SessionId, ItemId) {
    app.save_bot_auto_account(private_account(owner), Some("fixture-secret".into()))
        .await
        .unwrap();
    let request = receive(app, owner, "source", "original channel request").await;
    let id = app.item(request).await.unwrap().session_id;
    drain(app, id).await;
    (id, request)
}
fn child(request: ItemId) -> CreateAgent {
    CreateAgent {
        name: "worker".into(),
        input: "bounded work".into(),
        profile: None,
        request_id: Some(request),
    }
}
async fn project(app: &App, base: &Path, name: &str) -> crate::Project {
    let directory = base.join(name);
    std::fs::create_dir(&directory).unwrap();
    app.create_project(directory, Some(name.into()))
        .await
        .unwrap()
}
async fn update(app: &App, bot: SessionId, config: BotConfiguration) -> BotView {
    let revision = app.session(bot).await.unwrap().session.revision;
    app.update_bot(bot, config, revision).await.unwrap()
}

#[tokio::test]
async fn a_bot_without_business_projects_lists_only_its_hidden_fixed_workspace() {
    let temp = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&temp.path().join("data"), model.clone()).await;
    assert!(app.projects().await.unwrap().is_empty());
    app.bot_resources(None).await.unwrap();
    assert!(app.projects().await.unwrap().is_empty());
    let bot = bot(&app, vec![]).await;
    let id = bot.session.session.id;
    assert_eq!(
        bot.workspace.directory,
        app.data_directory()
            .join("bots")
            .join(id.to_string())
            .join("workspace")
    );
    assert_eq!(bot.session.workspace_id, bot.workspace.id);
    assert_eq!(bot.session.session.project_id, bot.workspace.id);
    assert!(app.projects().await.unwrap().is_empty());
    assert!(bot.configuration.allowed_projects.is_empty());
    assert_eq!(model.calls(id), 0);
    model
        .programs
        .lock()
        .unwrap()
        .insert(id, VecDeque::from([("list_workspaces", json!({}))]));
    // Give the manual compaction concrete history to remove.
    let input = format!(
        "direct simple task\n\n{}",
        "example context fact ".repeat(300)
    );
    app.followup(
        bot.session.session.selected_branch_id,
        ItemId::new(),
        input.into(),
        None,
    )
    .await
    .unwrap();
    drain(&app, id).await;
    let history = app.export_history(id).await.unwrap();
    let listed = history
        .iter()
        .flat_map(|(_, items)| items)
        .find_map(|part| match &part.body {
            ItemBody::Tool {
                name,
                progress:
                    ToolProgress::Finished {
                        result: Ok(output), ..
                    },
                ..
            } if name == "list_workspaces" => {
                Some(serde_json::from_str::<Value>(&output.text).unwrap())
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["id"], json!(bot.workspace.id));
    assert_eq!(listed[0]["self"], true);
    for request in model.requests.lock().unwrap().iter() {
        assert!(request.context.effective_context().iter().any(|record| matches!(&record.update,
            ContextUpdate::Environment { environment } if Path::new(&environment.cwd) == bot.workspace.directory)));
    }
    let revision = app.session(id).await.unwrap().session.revision;
    app.compact(id, revision).await.unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn trusted_bot_delegation_checks_current_grants_without_changing_ownership_or_request_route()
{
    let temp = tempfile::tempdir().unwrap();
    let app = open(&temp.path().join("data"), Arc::new(Model::default())).await;
    let allowed = project(&app, temp.path(), "allowed").await;
    let denied = project(&app, temp.path(), "denied").await;
    let bot = bot(&app, vec![allowed.id]).await;
    let owner = bot.session.session.id;
    let (id, request) = source(&app, owner).await;
    let host = app.collaboration(id, request).await.unwrap();
    let inherited = host
        .create(OperationId::new(), child(request))
        .await
        .unwrap();
    let explicit = host
        .create_in_workspace(OperationId::new(), child(request), allowed.id)
        .await
        .unwrap();
    assert!(matches!(
        host.create_in_workspace(OperationId::new(), child(request), denied.id)
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    let mut missing_route = child(request);
    missing_route.request_id = None;
    assert!(matches!(
        host.create(OperationId::new(), missing_route).await,
        Err(AshError::Config(_))
    ));
    drain(&app, id).await;
    assert_eq!(
        app.workspace(inherited.agent_id).await.unwrap(),
        bot.workspace
    );
    assert_eq!(app.workspace(explicit.agent_id).await.unwrap(), allowed);
    let child_view = app.session(explicit.agent_id).await.unwrap();
    assert_eq!(child_view.session.parent_id, Some(id));
    assert_eq!(child_view.session.root_id, id);
    assert_eq!(child_view.session.project_id, bot.workspace.id);
    assert_eq!(child_view.workspace_id, allowed.id);
    assert!(matches!(
        &app.item(request).await.unwrap().body,
        ItemBody::Message {
            source: ash_core::MessageSource::Channel { .. },
            ..
        }
    ));
    assert!(matches!(
        host.inject(OperationId::new(), SessionId::new(), "unrelated".into())
            .await,
        Err(AshError::App(AppError::NotFound))
    ));
    app.update_project(allowed.id, allowed.name.clone(), true)
        .await
        .unwrap();
    assert!(matches!(
        host.create_in_workspace(OperationId::new(), child(request), allowed.id)
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    let other_bot = self::bot(&app, vec![]).await;
    let revision = app.session(owner).await.unwrap().session.revision;
    assert!(matches!(
        app.update_bot(owner, configuration(vec![other_bot.workspace.id]), revision)
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn revocation_keeps_active_work_and_reports_but_blocks_new_executions() {
    let temp = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&temp.path().join("data"), model.clone()).await;
    let allowed = project(&app, temp.path(), "allowed").await;
    let bot = bot(&app, vec![allowed.id]).await;
    let owner = bot.session.session.id;
    let (id, request) = source(&app, owner).await;
    let host = app.collaboration(id, request).await.unwrap();
    let receipt = host
        .create_in_workspace(OperationId::new(), child(request), allowed.id)
        .await
        .unwrap();
    let idle = host
        .create_in_workspace(OperationId::new(), child(request), allowed.id)
        .await
        .unwrap()
        .agent_id;
    drain(&app, id).await;
    let release = Arc::new(Notify::new());
    model
        .holds
        .lock()
        .unwrap()
        .insert(receipt.agent_id, release.clone());
    let task = || AgentTask {
        input: "new child task".into(),
        request_id: Some(request),
    };
    host.followup(OperationId::new(), receipt.agent_id, task())
        .await
        .unwrap();
    model.reached(receipt.agent_id, 2).await;
    host.followup(OperationId::new(), receipt.agent_id, task())
        .await
        .unwrap();
    update(&app, owner, configuration(vec![])).await;
    let in_flight = app
        .session(receipt.agent_id)
        .await
        .unwrap()
        .active_turn_id
        .expect("revocation must not cancel the active Turn");
    let before = app.session(idle).await.unwrap();
    assert_eq!(before.queued, 0);
    assert!(before.active_turn_id.is_none());
    let history = app.export_history(idle).await.unwrap();
    let calls = model.calls(idle);
    assert!(matches!(
        app.compact(idle, before.session.revision).await,
        Err(AshError::App(AppError::Forbidden))
    ));
    assert_eq!(app.session(idle).await.unwrap().session, before.session);
    assert_eq!(app.export_history(idle).await.unwrap(), history);
    assert_eq!(model.calls(idle), calls);
    assert!(matches!(
        host.followup(OperationId::new(), receipt.agent_id, task())
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    assert!(matches!(
        host.create_in_workspace(OperationId::new(), child(request), allowed.id)
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    host.inject(
        OperationId::new(),
        receipt.agent_id,
        "progress is still allowed".into(),
    )
    .await
    .unwrap();
    model.holds.lock().unwrap().remove(&receipt.agent_id);
    release.notify_one();
    drain(&app, id).await;
    assert!(matches!(
        app.turn(in_flight).await.unwrap().state,
        TurnState::Finished {
            result: TurnResult::Stopped(StopReason::EndTurn),
            ..
        }
    ));
    assert_eq!(model.calls(receipt.agent_id), 2);
    let stopped = app.session(receipt.agent_id).await.unwrap();
    assert!(!stopped.dispatch_enabled);
    assert_eq!(stopped.queued, 2);
    host.interrupt(OperationId::new(), receipt.agent_id)
        .await
        .unwrap();
    app.stop(id).await.unwrap();
    drain(&app, id).await;
    assert_eq!(model.calls(receipt.agent_id), 2);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn copies_reopen_and_bot_deletion_keep_workspace_references_and_user_files() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let model = Arc::new(Model::default());
    let app = open(&data, model.clone()).await;
    let bot = bot(&app, vec![]).await;
    let id = bot.session.session.id;
    std::fs::write(bot.workspace.directory.join("keep.txt"), "do not delete").unwrap();
    let copy = SessionId::new();
    app.copy_session(id, copy).await.unwrap();
    assert_eq!(app.workspace(copy).await.unwrap(), bot.workspace);
    assert!(app
        .projects()
        .await
        .unwrap()
        .iter()
        .any(|project| project.id == bot.workspace.id));
    app.shutdown().await.unwrap();
    let app = open(&data, model).await;
    let reopened = app.bot(id).await.unwrap();
    assert!(reopened.configuration.enabled);
    assert_eq!(reopened.workspace, bot.workspace);
    assert_eq!(app.workspace(copy).await.unwrap(), bot.workspace);
    app.delete_bot(id, reopened.session.session.revision)
        .await
        .unwrap();
    assert!(app.session(copy).await.is_ok());
    assert_eq!(
        std::fs::read_to_string(bot.workspace.directory.join("keep.txt")).unwrap(),
        "do not delete"
    );
    assert_eq!(app.workspace(copy).await.unwrap(), bot.workspace);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn exact_bot_creation_retries_do_not_recreate_missing_workspaces_or_enable_work() {
    let temp = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&temp.path().join("data"), model.clone()).await;
    let request = CreateBot {
        id: SessionId::new(),
        config: configuration(vec![]),
    };
    let created = app.create_bot(request.clone()).await.unwrap();
    app.stop(request.id).await.unwrap();
    drain(&app, request.id).await;
    std::fs::remove_dir(&created.workspace.directory).unwrap();
    let replay = app.create_bot(request.clone()).await.unwrap();
    assert_eq!(replay.workspace, created.workspace);
    assert!(!replay.configuration.enabled);
    assert!(!replay.session.dispatch_enabled);
    assert!(!created.workspace.directory.exists());
    let mut changed = request;
    changed.config.name = "different creation".into();
    assert!(matches!(
        app.create_bot(changed).await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert_eq!(model.calls(created.session.session.id), 0);
    assert_eq!(app.bots().await.unwrap().len(), 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn model_workspace_tools_reveal_metadata_without_granting_control_or_unlisted_locations() {
    let temp = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&temp.path().join("data"), model.clone()).await;
    let allowed = project(&app, temp.path(), "allowed").await;
    let denied = project(&app, temp.path(), "denied").await;
    let unrelated = SessionId::new();
    app.create_session(unrelated, allowed.id, None, None)
        .await
        .unwrap();
    let bot = bot(&app, vec![allowed.id]).await;
    let owner = bot.session.session.id;
    let (id, request) = source(&app, owner).await;
    let host = app.collaboration(id, request).await.unwrap();
    let first_child = host
        .create_in_workspace(OperationId::new(), child(request), allowed.id)
        .await
        .unwrap()
        .agent_id;
    let second_child = host
        .create_in_workspace(OperationId::new(), child(request), allowed.id)
        .await
        .unwrap()
        .agent_id;
    drain(&app, id).await;
    model.programs.lock().unwrap().insert(id, VecDeque::from([
        ("list_workspaces", json!({})),
        ("query_workspace_agents", json!({"workspace":allowed.id})),
        ("spawn_agent", json!({"name":"allowed-worker","message":"bounded work","request_id":request,"workspace":allowed.id})),
        ("spawn_agent", json!({"name":"denied-worker","message":"not allowed","request_id":request,"workspace":denied.id})),
    ]));
    let next = receive(&app, owner, "inspect", "inspect and delegate").await;
    assert_eq!(app.item(next).await.unwrap().session_id, id);
    drain(&app, id).await;
    let history = app.export_history(id).await.unwrap();
    let outputs = history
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
        .collect::<Vec<_>>();
    let listing: Value = serde_json::from_str(
        &outputs
            .iter()
            .find(|(name, _)| *name == "list_workspaces")
            .unwrap()
            .1
            .as_ref()
            .unwrap()
            .text,
    )
    .unwrap();
    assert_eq!(listing.as_array().unwrap().len(), 2);
    assert!(listing
        .as_array()
        .unwrap()
        .iter()
        .any(|project| project["id"] == json!(allowed.id) && project["current"] == false));
    assert!(!listing
        .as_array()
        .unwrap()
        .iter()
        .any(|project| project["id"] == json!(denied.id)));
    let visible: Value = serde_json::from_str(
        &outputs
            .iter()
            .find(|(name, _)| *name == "query_workspace_agents")
            .unwrap()
            .1
            .as_ref()
            .unwrap()
            .text,
    )
    .unwrap();
    assert_eq!(visible.as_array().unwrap().len(), 3);
    let unrelated_view = visible
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == json!(unrelated))
        .unwrap();
    assert_eq!(unrelated_view["controllable"], false);
    assert_eq!(unrelated_view["can_start_work"], false);
    assert!(unrelated_view.get("config").is_none());
    for child in [first_child, second_child] {
        let entry = visible
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == json!(child))
            .unwrap();
        assert_eq!(entry["controllable"], true);
        assert_eq!(entry["can_start_work"], true);
    }
    let spawned = outputs
        .iter()
        .filter(|(name, _)| *name == "spawn_agent")
        .collect::<Vec<_>>();
    assert_eq!(spawned.len(), 2);
    let receipt: crate::AgentReceipt =
        serde_json::from_str(&spawned[0].1.as_ref().unwrap().text).unwrap();
    assert!(spawned[1].1.as_ref().unwrap_err().contains("forbidden"));
    assert_eq!(app.workspace(receipt.agent_id).await.unwrap(), allowed);
    let host = app.collaboration(id, request).await.unwrap();
    assert!(!host
        .list()
        .await
        .unwrap()
        .iter()
        .any(|view| view.session.id == unrelated));
    assert!(matches!(
        host.inject(
            OperationId::new(),
            unrelated,
            "visibility is not control".into()
        )
        .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    // A normal root's model cannot borrow the trusted host's cross-workspace privilege.
    model.programs.lock().unwrap().insert(
        unrelated,
        VecDeque::from([(
            "spawn_agent",
            json!({"name":"wrong-location","message":"not permitted","workspace":denied.id}),
        )]),
    );
    let branch = app
        .session(unrelated)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    app.followup(
        branch,
        ItemId::new(),
        "attempt another location".into(),
        None,
    )
    .await
    .unwrap();
    drain(&app, unrelated).await;
    assert_eq!(app.sessions(None, Some(unrelated)).await.unwrap().len(), 1);
    let history = app.export_history(unrelated).await.unwrap();
    assert!(history
        .iter()
        .flat_map(|(_, items)| items)
        .any(|part| matches!(&part.body,
        ItemBody::Tool { name, progress: ToolProgress::Finished { result: Err(error), .. }, .. }
            if name == "spawn_agent" && error.contains("forbidden"))));
    app.shutdown().await.unwrap();
}

#[test]
fn creation_rechecks_the_latest_grant_after_filesystem_preflight() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let app = open(&temp.path().join("data"), Arc::new(Model::default())).await;
        let allowed = project(&app, temp.path(), "allowed").await;
        let bot = bot(&app, vec![allowed.id]).await;
        let owner = bot.session.session.id;
        let (id, source) = source(&app, owner).await;
        let host = app.collaboration(id, source).await.unwrap();
        let revision = app.session(owner).await.unwrap().session.revision;
        let (release, wait) = std::sync::mpsc::channel();
        let (entered, ready) = tokio::sync::oneshot::channel();
        let blocker = tokio::task::spawn_blocking(move || { let _ = entered.send(()); let _ = wait.recv(); });
        ready.await.unwrap();
        let operation = OperationId::new();
        let (created, updated) = tokio::join!(biased;
            host.create_in_workspace(operation, child(source), allowed.id),
            async {
                let updated = tokio::time::timeout(Duration::from_secs(5), app.update_bot(owner, configuration(vec![]), revision)).await;
                let _ = release.send(());
                updated
            }
        );
        blocker.await.unwrap();
        updated.unwrap().unwrap();
        assert!(matches!(created, Err(AshError::App(AppError::Forbidden))));
        assert_eq!(app.sessions(None, Some(id)).await.unwrap().len(), 1);
        update(&app, owner, configuration(vec![allowed.id])).await;
        let created = host.create_in_workspace(operation, child(source), allowed.id).await.unwrap();
        drain(&app, id).await;
        assert_eq!(app.workspace(created.agent_id).await.unwrap(), allowed);
        app.shutdown().await.unwrap();
    });
}

#[tokio::test]
async fn model_creation_rechecks_revocation_after_workspace_preflight() {
    use ash_core::{PartId, ToolContext};

    let temp = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let app = open(&temp.path().join("data"), model.clone()).await;
    let allowed = project(&app, temp.path(), "allowed").await;
    let bot = bot(&app, vec![allowed.id]).await;
    let owner = bot.session.session.id;
    let gate = Arc::new(Notify::new());
    model.holds.lock().unwrap().insert(owner, gate.clone());
    app.followup(
        bot.session.session.selected_branch_id,
        ItemId::new(),
        "start".into(),
        None,
    )
    .await
    .unwrap();
    model.reached(owner, 1).await;
    let turn = app.session(owner).await.unwrap().active_turn_id.unwrap();
    let context = ToolContext {
        session_id: owner,
        turn_id: turn,
        part_id: PartId::new(),
        cancellation: app.store.execution_cancellation(turn),
        deadline: None,
    };
    let spec =
        json!({"name":"delegate","message":"first task","profile":null,"workspace":allowed.id});
    let preflight = app
        .store
        .tool_workspace_preflight(context.clone(), allowed.id, spec.clone())
        .await
        .unwrap()
        .unwrap();
    crate::workspace::preflight(preflight.clone())
        .await
        .unwrap();
    update(&app, owner, configuration(vec![])).await;
    let result = app
        .store
        .create_tool_child(
            context,
            crate::storage::ToolChild {
                request: CreateAgent {
                    name: "delegate".into(),
                    input: "first task".into(),
                    profile: None,
                    request_id: None,
                },
                workspace: Some(allowed.id),
                spec,
                preflight: Some(preflight),
            },
            app.catalog.clone(),
            None,
        )
        .await;
    assert!(matches!(result, Err(AshError::App(AppError::Forbidden))));
    assert_eq!(app.sessions(None, Some(owner)).await.unwrap().len(), 1);
    gate.notify_one();
    drain(&app, owner).await;
    app.shutdown().await.unwrap();
}
