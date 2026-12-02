use super::latest_history;
use super::open;
use crate::{
    AgentTask, App, BotConfiguration, ChannelDelivery, ChannelInput, ChannelTransport, CreateBot,
    DeliveryOutcome, DeliveryState, ItemPreview, OperationId,
};
use ash_agent::Profile;
use ash_core::{
    AppError, AshError, BranchId, Input, InputMode, ItemBody, ItemId, MessageContent,
    MessageSource, ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, SessionId,
    StopReason, ToolCallId, TurnResult, TurnState,
};
use futures::StreamExt;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::sync::Notify;

const WAIT: Duration = Duration::from_secs(30);
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    SERIAL.lock().await
}

struct Scripted {
    bot_calls: AtomicUsize,
    child_calls: AtomicUsize,
    bot_tools: Mutex<Vec<Vec<String>>>,
    bot_inputs: Mutex<Vec<String>>,
    spawns: Mutex<Vec<Value>>,
    replies: Mutex<Vec<Value>>,
    report_inputs: Mutex<Vec<String>>,
    child_systems: Mutex<Vec<Option<String>>>,
    completions: Arc<Mutex<Vec<String>>>,
    gates: Mutex<HashMap<String, Arc<Notify>>>,
    hold_children: bool,
    hold_final: bool,
    fail_after_spawn: bool,
    final_started: Arc<Notify>,
    final_release: Arc<Notify>,
}
impl Scripted {
    fn new() -> Self {
        Self::with_holds(false, false)
    }
    fn holding_children() -> Self {
        Self::with_holds(true, false)
    }
    fn holding_final() -> Self {
        Self::with_holds(false, true)
    }
    fn failing_after_spawn() -> Self {
        Self {
            fail_after_spawn: true,
            ..Self::holding_children()
        }
    }
    fn with_holds(hold_children: bool, hold_final: bool) -> Self {
        Self {
            bot_calls: AtomicUsize::new(0),
            child_calls: AtomicUsize::new(0),
            bot_tools: Mutex::new(Vec::new()),
            bot_inputs: Mutex::new(Vec::new()),
            spawns: Mutex::new(Vec::new()),
            replies: Mutex::new(Vec::new()),
            report_inputs: Mutex::new(Vec::new()),
            child_systems: Mutex::new(Vec::new()),
            completions: Arc::new(Mutex::new(Vec::new())),
            gates: Mutex::new(HashMap::new()),
            hold_children,
            hold_final,
            fail_after_spawn: false,
            final_started: Arc::new(Notify::new()),
            final_release: Arc::new(Notify::new()),
        }
    }
    fn release(&self, id: ItemId) {
        self.gates
            .lock()
            .unwrap()
            .entry(id.to_string())
            .or_default()
            .notify_one();
    }
    fn gate(&self, key: &str) -> Arc<Notify> {
        self.gates
            .lock()
            .unwrap()
            .entry(key.to_owned())
            .or_default()
            .clone()
    }
    fn finish(&self, text: &str) -> ModelStream {
        Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text(text.to_owned())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ]))
    }
}

fn assert_bot_coordination_tools(names: &[String]) {
    for required in [
        "spawn_agent",
        "wait_agent",
        "list_workspaces",
        "query_workspace_agents",
    ] {
        assert!(names.iter().any(|name| name == required), "{names:?}");
    }
    for excluded in ["bot_reply", "bash", "edit", "write"] {
        assert!(!names.iter().any(|name| name == excluded), "{names:?}");
    }
}

impl ModelClient for Scripted {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, items) = request.context.current().unwrap();
        let text = input.text();
        let calls = items
            .iter()
            .filter_map(|item| item.tool_call())
            .collect::<Vec<_>>();
        let tool = |name: &str, args: Value| ModelEvent::ToolCall {
            id: ToolCallId::new(),
            name: name.into(),
            arguments: args.to_string(),
        };
        if let Some(request_id) = request_id(&text) {
            self.bot_calls.fetch_add(1, Ordering::SeqCst);
            self.bot_inputs.lock().unwrap().push(text.clone());
            let names = request
                .tools
                .iter()
                .map(|tool| tool.name.clone())
                .collect::<Vec<_>>();
            assert_bot_coordination_tools(&names);
            self.bot_tools.lock().unwrap().push(names);
            if calls.iter().any(|call| call.name == "spawn_agent") {
                if self.fail_after_spawn {
                    return Err(ProtocolError::Upstream {
                        status: 400,
                        message: "coordinator failed after accepting the child task".into(),
                    });
                }
                if self.hold_final {
                    let started = self.final_started.clone();
                    let release = self.final_release.clone();
                    return Ok(Box::pin(futures::stream::once(async move {
                        started.notify_one();
                        release.notified().await;
                        Ok(ModelEvent::Stop(StopReason::EndTurn))
                    })));
                }
                return Ok(Box::pin(futures::stream::iter([Ok(ModelEvent::Stop(
                    StopReason::EndTurn,
                ))])));
            }
            let args = json!({
                "name": "project implementation",
                "message": format!("child:{request_id}"),
                "profile": "default",
                "request_id": request_id,
            });
            self.spawns.lock().unwrap().push(args.clone());
            return Ok(Box::pin(futures::stream::iter([
                Ok(tool("spawn_agent", args)),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])));
        }
        if let Some(requests) = request_ids(&text) {
            self.bot_calls.fetch_add(1, Ordering::SeqCst);
            let names = request
                .tools
                .iter()
                .map(|tool| tool.name.clone())
                .collect::<Vec<_>>();
            assert_bot_coordination_tools(&names);
            self.bot_tools.lock().unwrap().push(names);
            self.report_inputs.lock().unwrap().push(text.clone());
            let request_id = requests[0];
            let args = json!({
                "request_id": request_id,
                "message": format!("reply:{request_id}"),
            });
            self.replies.lock().unwrap().push(args.clone());
            return Ok(self.finish(&format!("reply:{request_id}")));
        }
        self.child_calls.fetch_add(1, Ordering::SeqCst);
        self.child_systems
            .lock()
            .unwrap()
            .push(request.system.clone());
        let key = child_key(&text).expect("child task should carry its request id");
        let text = format!("finished:{key}");
        if self.hold_children {
            let gate = self.gate(&key);
            let completions = self.completions.clone();
            let completed = key.clone();
            return Ok(Box::pin(
                futures::stream::once(async move {
                    gate.notified().await;
                    completions.lock().unwrap().push(completed);
                    Ok(ModelEvent::Text(text))
                })
                .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                    StopReason::EndTurn,
                ))])),
            ));
        }
        Ok(self.finish(&text))
    }
}

fn request_id(text: &str) -> Option<ItemId> {
    let start = text.find("<request request_id=\"")? + "<request request_id=\"".len();
    let rest = &text[start..];
    let end = rest.find('"')?;
    rest[..end].parse().ok()
}

fn request_ids(text: &str) -> Option<Vec<ItemId>> {
    let start = text.find("<requests request_ids=\"")? + "<requests request_ids=\"".len();
    let rest = &text[start..];
    let end = rest.find('"')?;
    let ids = rest[..end]
        .split_whitespace()
        .filter_map(|id| id.parse().ok())
        .collect::<Vec<_>>();
    (!ids.is_empty()).then_some(ids)
}

fn child_key(text: &str) -> Option<String> {
    let start = text.find("child:")? + "child:".len();
    let rest = &text[start..];
    let end = rest
        .find(|character: char| !(character.is_ascii_hexdigit() || character == '-'))
        .unwrap_or(rest.len());
    Some(rest[..end].to_owned())
}

async fn create_bot(app: &App, project_id: ash_core::ProjectId, name: &str) -> SessionId {
    let bot = SessionId::new();
    let view = app
        .create_bot(CreateBot {
            id: bot,
            config: BotConfiguration {
                name: name.into(),
                profile: crate::BotProfile::builtin().unwrap(),
                allowed_projects: vec![project_id],
                model: Some("p/m".into()),
                enabled: true,
            },
        })
        .await
        .unwrap();
    assert!(view.configuration.enabled);
    bot
}

fn channel_input(conversation: &str, external_id: &str, sender: &str, text: &str) -> ChannelInput {
    ChannelInput {
        external_id: external_id.into(),
        conversation: conversation.into(),
        sender: sender.into(),
        reply_context: Some(format!("context:{external_id}")),
        input: Input::user(text),
    }
}

async fn qq_account(app: &App, owner: SessionId) -> (crate::BotAutoAccount, Option<String>) {
    let account = crate::BotAutoAccount {
        bot_id: owner,
        transport: ChannelTransport::Qq {
            app_id: "bot-test".into(),
        },
    };
    let account_id = account.transport.account_id().unwrap();
    app.save_bot_auto_account(account.clone(), Some("fixture-secret".into()))
        .await
        .unwrap();
    let version = app
        .channel_credential_versions()
        .await
        .unwrap()
        .remove(&account_id);
    (account, version)
}

async fn receive_qq(
    app: &App,
    account: &crate::BotAutoAccount,
    version: &Option<String>,
    input: ChannelInput,
) -> crate::ChannelReceipt {
    app.receive_from_account(account.clone(), version.clone(), input, "Trusted".into())
        .await
        .unwrap()
        .unwrap()
}

async fn wait_for_spawns(model: &Scripted, count: usize) {
    tokio::time::timeout(WAIT, async {
        loop {
            if model.spawns.lock().unwrap().len() >= count {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

async fn wait_for_children(app: &App, bot: SessionId, count: usize) {
    tokio::time::timeout(WAIT, async {
        loop {
            let children = app
                .sessions(None, Some(bot))
                .await
                .unwrap()
                .into_iter()
                .filter(|view| view.session.id != bot)
                .count();
            if children >= count {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

async fn is_pending(app: &App, id: ItemId) -> bool {
    let item = app.item(id).await.unwrap();
    matches!(
        app.turn(item.turn_id).await.unwrap().state,
        TurnState::Pending { .. }
    )
}

fn message_text(item: &ash_core::Item) -> String {
    match &item.body {
        ItemBody::Message { content, .. } => content
            .iter()
            .filter_map(|part| match part {
                MessageContent::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect(),
        _ => panic!("expected message item"),
    }
}

async fn wait_for_delivery(app: &App, bot: SessionId, input: ItemId) -> ChannelDelivery {
    tokio::time::timeout(WAIT, async {
        loop {
            let deliveries = match app.deliveries(Some(bot)).await {
                Ok(deliveries) => deliveries,
                Err(error) => {
                    let shutdown = app.shutdown().await;
                    panic!("delivery query failed: {error}; runtime result: {shutdown:?}");
                }
            };
            if let Some(delivery) = deliveries.into_iter().find(|delivery| {
                delivery.input_id == input && delivery.state == DeliveryState::Pending
            }) {
                break delivery;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for delivery of {input}"))
}

async fn wait_for_queued(app: &App, bot: SessionId, count: usize) {
    tokio::time::timeout(WAIT, async {
        loop {
            if app.session(bot).await.unwrap().queued >= count {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

async fn wait_for_idle(app: &App, bot: SessionId) {
    tokio::time::timeout(WAIT, async {
        loop {
            if app.session(bot).await.unwrap().active_turn_id.is_none() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn bot_creation_replays_survive_edits_default_changes_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::new());
    let models = Arc::new(
        crate::Models::from_config(
            serde_json::from_value(json!({
                "providers": {"p": {"api_key": "test", "models": {
                    "m": {"protocol": "openai", "context_window": 200000},
                    "other": {"protocol": "openai", "context_window": 200000}
                }}}
            }))
            .unwrap(),
        )
        .unwrap()
        .with_client("p/m", model.clone())
        .unwrap()
        .with_client("p/other", model)
        .unwrap(),
    );
    let config = crate::AppConfig {
        data_dir: dir.path().into(),
        ..Default::default()
    };
    let app = App::open(config.clone(), models.clone()).await.unwrap();
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let request = CreateBot {
        id: SessionId::new(),
        config: BotConfiguration {
            name: "Original".into(),
            profile: crate::BotProfile::builtin().unwrap(),
            allowed_projects: vec![project.id],
            model: None,
            enabled: true,
        },
    };
    let created = app.create_bot(request.clone()).await.unwrap();
    assert_eq!(created.session.session.config.model.as_str(), "p/m");
    app.set_default_model("p/other".into()).await.unwrap();
    let updated = app
        .update_bot(
            request.id,
            BotConfiguration {
                name: "Edited".into(),
                ..request.config.clone()
            },
            created.session.session.revision,
        )
        .await
        .unwrap();
    assert_eq!(
        updated.session.session.config.model.as_str(),
        "p/other",
        "null model selects the current default on update"
    );
    let replay = app.create_bot(request.clone()).await.unwrap();
    assert_eq!(replay.session.session.title.as_deref(), Some("Edited"));
    assert_eq!(
        replay.session.session.revision,
        updated.session.session.revision
    );
    app.shutdown().await.unwrap();

    let app = App::open(config, models).await.unwrap();
    let replay = app.create_bot(request.clone()).await.unwrap();
    assert!(
        replay.configuration.enabled,
        "restart must preserve automatic permission"
    );
    assert_eq!(replay.session.bot_enabled, Some(true));
    assert_eq!(replay.session.session.config.model.as_str(), "p/other");
    let mut changed = request;
    changed.config.name = "Different request".into();
    assert!(matches!(
        app.create_bot(changed).await,
        Err(AshError::App(AppError::Conflict))
    ));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_stale_configuration_cannot_undo_an_idle_bot_stop() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Arc::new(Scripted::new())).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let bot = create_bot(&app, project.id, "Receiver").await;
    let before = app.session(bot).await.unwrap();
    assert_eq!(before.bot_enabled, Some(true));
    app.stop(bot).await.unwrap();
    let config = BotConfiguration {
        name: "Stale edit".into(),
        profile: crate::BotProfile::builtin().unwrap(),
        allowed_projects: vec![],
        model: None,
        enabled: true,
    };
    assert!(matches!(
        app.update_bot(bot, config, before.session.revision).await,
        Err(AshError::App(AppError::Conflict))
    ));
    let stopped = app.session(bot).await.unwrap();
    assert_eq!(stopped.bot_enabled, Some(false));
    assert!(stopped.session.revision > before.session.revision);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn branch_paused_bot_ignores_ingress_and_configuration_until_explicitly_enabled() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::new());
    let app = open(dir.path(), model.clone()).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let owner = create_bot(&app, project.id, "Receiver").await;
    let (account, version) = qq_account(&app, owner).await;
    let seed = receive_qq(
        &app,
        &account,
        &version,
        channel_input("c2c:trusted", "seed", "trusted", "initial request"),
    )
    .await;
    let bot = app.item(seed.input_item_id).await.unwrap().session_id;
    wait_for_delivery(&app, bot, seed.input_item_id).await;
    app.drain(bot).await.unwrap();
    let calls = model.bot_calls.load(Ordering::SeqCst);
    let initial = app.session(bot).await.unwrap();
    let original_branch = initial.session.selected_branch_id;
    app.fork(bot, BranchId::new(), None, initial.session.revision)
        .await
        .unwrap();
    let forked = app.session(bot).await.unwrap();
    app.select_branch(bot, original_branch, forked.session.revision)
        .await
        .unwrap();
    let paused = app.session(bot).await.unwrap();
    assert_eq!(paused.bot_enabled, Some(true));
    assert!(!paused.dispatch_enabled);
    assert!(!paused.stopping);
    assert!(paused.active_turn_id.is_none());

    let request = receive_qq(
        &app,
        &account,
        &version,
        channel_input("c2c:trusted", "branch-paused", "trusted", "wait for resume"),
    )
    .await;
    assert!(request.fresh);
    app.drain(bot).await.unwrap();
    let queued = app.session(bot).await.unwrap();
    assert_eq!(queued.bot_enabled, Some(true));
    assert!(!queued.dispatch_enabled);
    assert_eq!(queued.queued, 1);
    assert!(is_pending(&app, request.input_item_id).await);
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), calls);

    let updated = app
        .update_bot(
            owner,
            BotConfiguration {
                name: "Renamed while paused".into(),
                profile: crate::BotProfile::builtin().unwrap(),
                allowed_projects: vec![],
                model: Some("p/m".into()),
                enabled: true,
            },
            app.session(owner).await.unwrap().session.revision,
        )
        .await
        .unwrap();
    assert!(updated.configuration.enabled);

    app.drain(bot).await.unwrap();
    let still_paused = app.session(bot).await.unwrap();
    assert_eq!(still_paused.bot_enabled, Some(true));
    assert!(!still_paused.dispatch_enabled);
    assert_eq!(still_paused.queued, 1);
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), calls);
    assert_eq!(app.deliveries(Some(bot)).await.unwrap().len(), 1);

    app.set_bot_enabled(owner, true).await.unwrap();
    let delivery = wait_for_delivery(&app, bot, request.input_item_id).await;
    assert_eq!(delivery.text, format!("reply:{}", request.input_item_id));
    app.drain(bot).await.unwrap();
    assert_eq!(app.session(bot).await.unwrap().queued, 0);
    assert_eq!(model.spawns.lock().unwrap().len(), 2);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn enabling_a_bot_through_configuration_resumes_queued_channel_input() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::new());
    let app = open(dir.path(), model.clone()).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let owner = create_bot(&app, project.id, "Receiver").await;
    app.stop(owner).await.unwrap();
    let (account, version) = qq_account(&app, owner).await;
    let request = receive_qq(
        &app,
        &account,
        &version,
        channel_input("c2c:trusted", "disabled", "trusted", "wait for enable"),
    )
    .await;
    let bot = app.item(request.input_item_id).await.unwrap().session_id;
    let owner_revision = app.session(owner).await.unwrap().session.revision;
    assert!(request.fresh);
    app.drain(bot).await.unwrap();
    let disabled = app.session(bot).await.unwrap();
    assert_eq!(disabled.bot_enabled, Some(false));
    assert!(!disabled.dispatch_enabled);
    assert_eq!(disabled.queued, 1);
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), 0);

    let enabled = app
        .update_bot(
            owner,
            BotConfiguration {
                name: "Receiver".into(),
                profile: crate::BotProfile::builtin().unwrap(),
                allowed_projects: vec![],
                model: Some("p/m".into()),
                enabled: true,
            },
            owner_revision,
        )
        .await
        .unwrap();
    assert!(enabled.configuration.enabled);
    assert_eq!(enabled.session.bot_enabled, Some(true));
    assert_eq!(enabled.session.session.revision, owner_revision + 1);
    let delivery = wait_for_delivery(&app, bot, request.input_item_id).await;
    assert_eq!(delivery.text, format!("reply:{}", request.input_item_id));
    app.drain(bot).await.unwrap();
    assert_eq!(app.session(bot).await.unwrap().queued, 0);
    assert_eq!(model.spawns.lock().unwrap().len(), 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_configuration_always_uses_the_builtin_profile() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Arc::new(Scripted::new())).await;
    let request = CreateBot {
        id: SessionId::new(),
        config: BotConfiguration {
            name: "Strict".into(),
            profile: crate::BotProfile::builtin().unwrap(),
            allowed_projects: vec![],
            model: None,
            enabled: false,
        },
    };
    let view = app.create_bot(request.clone()).await.unwrap();
    assert!(
        serde_json::to_value(view.session.session.config.profile.unwrap())
            .unwrap()
            .get("strict_tools")
            .is_none()
    );
    let mut old_payload = serde_json::to_value(&request.config).unwrap();
    old_payload["profile"] = serde_json::to_value(Profile::builtin("bot").unwrap()).unwrap();
    assert!(serde_json::from_value::<BotConfiguration>(old_payload).is_err());
    let mut custom = request;
    custom.id = SessionId::new();
    custom.config.profile.skills = vec!["fixture".into()];
    let created = app.create_bot(custom).await.unwrap();
    assert_eq!(
        created.configuration.profile,
        crate::BotProfile::builtin().unwrap()
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_delegates_concurrent_requests_and_answers_out_of_order_reports() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::holding_children());
    let app = open(dir.path(), model.clone()).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let owner = create_bot(&app, project.id, "Receiver").await;
    let (account, version) = qq_account(&app, owner).await;

    let first = receive_qq(
        &app,
        &account,
        &version,
        channel_input("c2c:trusted", "a-1", "trusted", "first request"),
    )
    .await;
    let second = receive_qq(
        &app,
        &account,
        &version,
        channel_input("c2c:trusted", "b-1", "trusted", "second request"),
    )
    .await;
    let bot = app.item(first.input_item_id).await.unwrap().session_id;
    assert!(first.fresh);
    assert!(second.fresh);
    let first_message = app.item(first.input_item_id).await.unwrap();
    assert!(matches!(
        &first_message.body,
        ItemBody::Message { source: MessageSource::Channel { channel_id, sender }, .. }
            if channel_id == &app.bot(owner).await.unwrap().threads[0].channel_id && sender == "trusted"
    ));
    assert_eq!(message_text(&first_message), "first request");
    let second_message = app.item(second.input_item_id).await.unwrap();
    assert!(matches!(
        &second_message.body,
        ItemBody::Message { source: MessageSource::Channel { channel_id, sender }, .. }
            if channel_id == &app.bot(owner).await.unwrap().threads[0].channel_id && sender == "trusted"
    ));
    assert_eq!(message_text(&second_message), "second request");

    wait_for_spawns(&model, 2).await;
    wait_for_children(&app, bot, 2).await;
    let spawns = model.spawns.lock().unwrap().clone();
    assert_eq!(spawns.len(), 2);
    for request_id in [first.input_item_id, second.input_item_id] {
        let expected = request_id.to_string();
        let spawn = spawns
            .iter()
            .find(|value| value["request_id"].as_str() == Some(expected.as_str()))
            .unwrap_or_else(|| panic!("missing spawn for {request_id}"));
        assert_eq!(spawn["profile"].as_str(), Some("default"));
        let expected_message = format!("child:{request_id}");
        assert_eq!(spawn["message"].as_str(), Some(expected_message.as_str()));
    }
    let children = app.sessions(None, Some(bot)).await.unwrap();
    assert_eq!(children.len(), 3);
    for child in children.iter().filter(|view| view.session.id != bot) {
        assert_eq!(child.session.parent_id, Some(bot));
        assert_eq!(
            child.session.config.profile.as_ref().map(Profile::name),
            Some("default")
        );
    }
    assert!(model
        .child_systems
        .lock()
        .unwrap()
        .iter()
        .all(|system| !system
            .as_deref()
            .unwrap_or_default()
            .contains("responsive project coordinator")));
    for names in model.bot_tools.lock().unwrap().iter() {
        assert_bot_coordination_tools(names);
    }

    assert!(app.deliveries(Some(bot)).await.unwrap().is_empty());
    model.release(second.input_item_id);
    let second_delivery = wait_for_delivery(&app, bot, second.input_item_id).await;
    assert_eq!(second_delivery.state, DeliveryState::Pending);
    assert_eq!(
        second_delivery.text,
        format!("reply:{}", second.input_item_id)
    );
    assert!(app
        .deliveries(Some(bot))
        .await
        .unwrap()
        .iter()
        .all(|delivery| delivery.input_id != first.input_item_id));
    assert!(model
        .report_inputs
        .lock()
        .unwrap()
        .iter()
        .any(|text| text.contains(&format!(
            "<requests request_ids=\"{}\"",
            second.input_item_id
        ))));

    model.release(first.input_item_id);
    let first_delivery = wait_for_delivery(&app, bot, first.input_item_id).await;
    assert_eq!(
        first_delivery.text,
        format!("reply:{}", first.input_item_id)
    );
    assert_eq!(model.spawns.lock().unwrap().len(), 2);
    assert_eq!(model.replies.lock().unwrap().len(), 2);
    assert_eq!(
        *model.completions.lock().unwrap(),
        [
            second.input_item_id.to_string(),
            first.input_item_id.to_string()
        ]
    );
    let bot_inputs = model.bot_inputs.lock().unwrap().clone();
    for request_id in [first.input_item_id, second.input_item_id] {
        assert!(bot_inputs.iter().any(|text| {
            text.contains(&format!("<request request_id=\"{request_id}\">"))
                && text.contains("sender=\"trusted\">")
        }));
    }
    assert!(app
        .deliveries(Some(bot))
        .await
        .unwrap()
        .iter()
        .all(|delivery| delivery.state == DeliveryState::Pending));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn deleting_a_bot_cancels_its_active_tree_and_preserves_other_sessions() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::with_holds(true, true));
    let app = open(dir.path(), model.clone()).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let ordinary = SessionId::new();
    app.create_session(ordinary, project.id, None, None)
        .await
        .unwrap();
    let untouched = app.session(ordinary).await.unwrap();
    let owner = create_bot(&app, project.id, "Receiver").await;
    let (account, version) = qq_account(&app, owner).await;
    let request = receive_qq(
        &app,
        &account,
        &version,
        channel_input("c2c:trusted", "delete-1", "trusted", "start child"),
    )
    .await;
    let bot = app.item(request.input_item_id).await.unwrap().session_id;
    tokio::time::timeout(WAIT, model.final_started.notified())
        .await
        .unwrap();
    let child = tokio::time::timeout(WAIT, async {
        loop {
            if let Some(child) = app
                .sessions(None, Some(bot))
                .await
                .unwrap()
                .into_iter()
                .find(|view| view.session.parent_id == Some(bot) && view.active_turn_id.is_some())
            {
                break child;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        app.delete_bot(child.session.id, child.session.revision)
            .await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert_eq!(
        app.session(child.session.id).await.unwrap().active_turn_id,
        child.active_turn_id
    );
    let root = app.session(bot).await.unwrap();
    assert!(root.active_turn_id.is_some());
    tokio::time::timeout(WAIT, app.delete_session(bot, root.session.revision))
        .await
        .unwrap()
        .unwrap();
    let owner_revision = app.session(owner).await.unwrap().session.revision;
    app.delete_bot(owner, owner_revision).await.unwrap();
    for id in [owner, bot, child.session.id] {
        assert!(matches!(
            app.session(id).await,
            Err(AshError::App(AppError::NotFound))
        ));
    }
    assert!(matches!(
        app.item(request.input_item_id).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert!(app.channels().await.unwrap().is_empty());
    assert_eq!(
        serde_json::to_value(app.session(ordinary).await.unwrap()).unwrap(),
        serde_json::to_value(untouched).unwrap()
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn delivery_retries_do_not_create_duplicate_bot_work() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::new());
    let app = open(dir.path(), model.clone()).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let owner = create_bot(&app, project.id, "Receiver").await;
    let (account, version) = qq_account(&app, owner).await;
    let request = receive_qq(
        &app,
        &account,
        &version,
        channel_input("c2c:trusted", "message-1", "trusted", "retry me"),
    )
    .await;
    let bot = app.item(request.input_item_id).await.unwrap().session_id;
    let pending = wait_for_delivery(&app, bot, request.input_item_id).await;
    wait_for_idle(&app, bot).await;
    let bot_calls = model.bot_calls.load(Ordering::SeqCst);
    let child_calls = model.child_calls.load(Ordering::SeqCst);
    let spawns = model.spawns.lock().unwrap().len();

    let (claimed, channel) = app.claim_delivery().await.unwrap().unwrap();
    assert_eq!(claimed.id, pending.id);
    assert_eq!(channel.transport, account.transport);
    let failed = app
        .finish_delivery(
            claimed.id.clone(),
            DeliveryOutcome::failed("known rejection"),
        )
        .await
        .unwrap();
    assert_eq!(failed.state, DeliveryState::Failed);
    let retried = app.retry_delivery(claimed.id.clone()).await.unwrap();
    assert_eq!(retried.state, DeliveryState::Pending);
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), bot_calls);
    assert_eq!(model.child_calls.load(Ordering::SeqCst), child_calls);
    assert_eq!(model.spawns.lock().unwrap().len(), spawns);

    let (claimed, _) = app.claim_delivery().await.unwrap().unwrap();
    assert_eq!(claimed.attempts, 2);
    let unknown = app
        .finish_delivery(
            claimed.id.clone(),
            DeliveryOutcome::unknown("ambiguous send"),
        )
        .await
        .unwrap();
    assert_eq!(unknown.state, DeliveryState::Unknown);
    assert!(matches!(
        app.retry_delivery(claimed.id.clone()).await,
        Err(AshError::App(AppError::Conflict))
    ));
    let retried = app
        .retry_unknown_delivery(claimed.id.clone())
        .await
        .unwrap();
    assert_eq!(retried.state, DeliveryState::Pending);
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), bot_calls);
    assert_eq!(model.child_calls.load(Ordering::SeqCst), child_calls);
    assert_eq!(model.spawns.lock().unwrap().len(), spawns);

    let (claimed, _) = app.claim_delivery().await.unwrap().unwrap();
    assert_eq!(claimed.attempts, 3);
    let sent = app
        .finish_delivery(claimed.id, DeliveryOutcome::sent("receipt-1"))
        .await
        .unwrap();
    assert_eq!(sent.state, DeliveryState::Sent);
    assert_eq!(app.deliveries(Some(bot)).await.unwrap().len(), 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn duplicate_ingress_is_idempotent_and_changed_replays_conflict() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::new());
    let app = open(dir.path(), model.clone()).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let owner = create_bot(&app, project.id, "Receiver").await;
    let (account, version) = qq_account(&app, owner).await;
    let original = channel_input("c2c:trusted", "same-event", "trusted", "original");
    let first = receive_qq(&app, &account, &version, original.clone()).await;
    let bot = app.item(first.input_item_id).await.unwrap().session_id;
    assert!(first.fresh);
    wait_for_delivery(&app, bot, first.input_item_id).await;
    wait_for_idle(&app, bot).await;
    let bot_calls = model.bot_calls.load(Ordering::SeqCst);
    let child_calls = model.child_calls.load(Ordering::SeqCst);
    let spawns = model.spawns.lock().unwrap().len();
    let children = app.sessions(None, Some(bot)).await.unwrap().len();

    let duplicate = receive_qq(&app, &account, &version, original.clone()).await;
    assert!(!duplicate.fresh);
    assert_eq!(duplicate.input_item_id, first.input_item_id);
    app.drain(bot).await.unwrap();
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), bot_calls);
    assert_eq!(model.child_calls.load(Ordering::SeqCst), child_calls);
    assert_eq!(model.spawns.lock().unwrap().len(), spawns);
    assert_eq!(app.deliveries(Some(bot)).await.unwrap().len(), 1);
    assert_eq!(app.sessions(None, Some(bot)).await.unwrap().len(), children);

    let mut changed = original.clone();
    changed.input = Input::user("changed payload");
    assert!(matches!(
        app.receive_from_account(account.clone(), version.clone(), changed, "Trusted".into())
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    let mut changed = original.clone();
    changed.sender = "other".into();
    assert!(app
        .receive_from_account(account.clone(), version.clone(), changed, "Trusted".into())
        .await
        .unwrap()
        .is_none());
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), bot_calls);
    assert_eq!(app.deliveries(Some(bot)).await.unwrap().len(), 1);
    app.shutdown().await.unwrap();
}

async fn stopped_bot_with_queued_report(
    dir: &Path,
    model: Arc<Scripted>,
) -> (App, SessionId, SessionId, ItemId) {
    let app = open(dir, model.clone()).await;
    let project = app.create_project(dir.into(), None).await.unwrap();
    let owner = create_bot(&app, project.id, "Receiver").await;
    let (account, version) = qq_account(&app, owner).await;
    let request = receive_qq(
        &app,
        &account,
        &version,
        channel_input("c2c:trusted", "stop-event", "trusted", "finish after stop"),
    )
    .await;
    let bot = app.item(request.input_item_id).await.unwrap().session_id;
    tokio::time::timeout(WAIT, model.final_started.notified())
        .await
        .unwrap();
    wait_for_queued(&app, bot, 1).await;
    app.stop(owner).await.unwrap();
    model.final_release.notify_one();
    wait_for_idle(&app, bot).await;
    (app, owner, bot, request.input_item_id)
}

#[tokio::test]
async fn stop_between_child_completion_and_report_does_not_resume_the_bot() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::holding_final());
    let (app, _owner, bot, _request) =
        stopped_bot_with_queued_report(dir.path(), model.clone()).await;
    let account = app.bot_auto_accounts().await.unwrap().pop().unwrap();
    let version = app
        .channel_credential_versions()
        .await
        .unwrap()
        .remove(&account.transport.account_id().unwrap());
    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), crate::Scope::Session { session_id: bot })
        .await
        .unwrap();
    let queued_channel = receive_qq(
        &app,
        &account,
        &version,
        channel_input(
            "c2c:trusted",
            "paused-event",
            "trusted",
            "queued while paused",
        ),
    )
    .await;
    assert!(queued_channel.fresh);
    tokio::time::timeout(WAIT, async {
        while let Some(event) = observer.recv().await {
            if let crate::Observed::Change { change, .. } = event {
                if matches!(change.as_ref(), crate::Change::QueueChanged { session_id } if *session_id == bot) {
                    return;
                }
            }
        }
        panic!("observer closed before the channel queue changed");
    }).await.unwrap();
    let bots = app.bots().await.unwrap();
    assert_eq!(bots.len(), 1);
    assert!(!bots[0].configuration.enabled);
    let view = app.session(bot).await.unwrap();
    assert!(!view.dispatch_enabled);
    assert!(view.queued >= 1);
    let queued = app
        .queue_page(bot, view.session.selected_branch_id, None)
        .await
        .unwrap();
    assert!(queued.items.iter().any(|item| {
        item.id == queued_channel.input_item_id
            && matches!(
                &item.body,
                ItemPreview::Message {
                    source: crate::MessageSourcePreview::Channel { .. },
                    ..
                }
            )
            && queued.turns.iter().any(|turn| {
                turn.id == item.turn_id && matches!(turn.state, TurnState::Pending { .. })
            })
    }));
    assert!(queued.items.iter().any(|item| {
        matches!(
            &item.body,
            ItemPreview::Message {
                source: crate::MessageSourcePreview::AgentFinished { .. },
                ..
            }
        ) && queued
            .turns
            .iter()
            .any(|turn| turn.id == item.turn_id && matches!(turn.state, TurnState::Pending { .. }))
    }));
    assert!(app.deliveries(Some(bot)).await.unwrap().is_empty());
    assert!(model.report_inputs.lock().unwrap().is_empty());
    let calls = model.bot_calls.load(Ordering::SeqCst);
    app.drain(bot).await.unwrap();
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), calls);
    assert!(app.deliveries(Some(bot)).await.unwrap().is_empty());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_bot_runs_a_late_child_report_without_retrying_failed_input() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::failing_after_spawn());
    let app = open(dir.path(), model.clone()).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let owner = create_bot(&app, project.id, "Receiver").await;
    let (account, version) = qq_account(&app, owner).await;
    let request = receive_qq(
        &app,
        &account,
        &version,
        channel_input(
            "c2c:trusted",
            "failed-coordinator",
            "trusted",
            "delegate then fail",
        ),
    )
    .await;
    let bot = app.item(request.input_item_id).await.unwrap().session_id;
    wait_for_spawns(&model, 1).await;
    wait_for_idle(&app, bot).await;
    let failed = app.session(bot).await.unwrap();
    assert_eq!(failed.bot_enabled, Some(true));
    assert!(
        matches!(&failed.last_result, Some(TurnResult::Failed(error)) if error.contains("coordinator failed"))
    );
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), 2);
    assert!(!is_pending(&app, request.input_item_id).await);
    let failed_execution = app
        .export_history(bot)
        .await
        .unwrap()
        .into_iter()
        .find(|(turn, _)| {
            matches!(
                turn.state,
                TurnState::Finished {
                    result: TurnResult::Failed(_),
                    ..
                }
            )
        })
        .unwrap()
        .0;

    model.release(request.input_item_id);
    tokio::time::timeout(WAIT, app.drain(bot))
        .await
        .unwrap()
        .unwrap();
    let snapshot = latest_history(&app, bot).await;
    let report_id = snapshot
        .items
        .iter()
        .find_map(|item| match &item.body {
            ItemPreview::Message {
                source: crate::MessageSourcePreview::AgentFinished { .. },
                ..
            } => Some(item.id),
            _ => None,
        })
        .unwrap();
    let report = app.item(report_id).await.unwrap();
    assert!(
        matches!(&report.body, ItemBody::Message { submission: Some(submission), .. } if submission.original_mode == InputMode::Followup)
    );
    assert_eq!(
        request_ids(&message_text(&report)),
        Some(vec![request.input_item_id])
    );
    let delivery = wait_for_delivery(&app, bot, request.input_item_id).await;
    tokio::time::timeout(WAIT, app.drain(bot))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delivery.text, format!("reply:{}", request.input_item_id));
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), 3);
    assert_eq!(
        model.bot_inputs.lock().unwrap().len(),
        2,
        "the failed original input must not be retried"
    );
    assert_eq!(model.spawns.lock().unwrap().len(), 1);
    assert_eq!(
        app.turn(failed_execution.id).await.unwrap().state,
        failed_execution.state
    );
    assert!(!is_pending(&app, report_id).await);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn child_progress_inject_does_not_wake_an_idle_bot_but_terminal_followup_does() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::new());
    let app = open(dir.path(), model.clone()).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let owner = create_bot(&app, project.id, "Receiver").await;
    let (account, version) = qq_account(&app, owner).await;
    let request = receive_qq(
        &app,
        &account,
        &version,
        channel_input(
            "c2c:trusted",
            "progress-request",
            "trusted",
            "delegate work",
        ),
    )
    .await;
    let bot = app.item(request.input_item_id).await.unwrap().session_id;
    tokio::time::timeout(WAIT, app.drain(bot))
        .await
        .unwrap()
        .unwrap();
    let idle = app.session(bot).await.unwrap();
    assert_eq!(idle.bot_enabled, Some(true));
    assert!(idle.active_turn_id.is_none());
    assert_eq!(idle.queued, 0);
    let calls = model.bot_calls.load(Ordering::SeqCst);
    assert_eq!(calls, 3);
    let child = app
        .sessions(None, Some(bot))
        .await
        .unwrap()
        .into_iter()
        .find(|view| view.session.parent_id == Some(bot))
        .unwrap()
        .session
        .id;
    let child_source = app
        .export_history(child)
        .await
        .unwrap()
        .into_iter()
        .flat_map(|(_, items)| items)
        .find(|item| matches!(&item.body, ItemBody::Message { submission: Some(submission), .. } if submission.original_mode == InputMode::Followup))
        .unwrap()
        .id;
    let child_host = app.collaboration(child, child_source).await.unwrap();
    let unrelated = SessionId::new();
    app.create_session(unrelated, project.id, None, None)
        .await
        .unwrap();
    assert!(matches!(
        child_host
            .inject(OperationId::new(), unrelated, "not related".into())
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    let progress = child_host
        .inject(
            OperationId::new(),
            bot,
            "progress only; not a new task".into(),
        )
        .await
        .unwrap();
    tokio::time::timeout(WAIT, app.drain(bot))
        .await
        .unwrap()
        .unwrap();
    let queued = app.session(bot).await.unwrap();
    assert_eq!(queued.bot_enabled, Some(true));
    assert!(!queued.dispatch_enabled);
    assert!(queued.active_turn_id.is_none());
    assert_eq!(queued.queued, 1);
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), calls);
    let input = app.item(progress.input_item_id).await.unwrap();
    assert!(matches!(&input.body, ItemBody::Message {
        source: MessageSource::Agent { source: ash_core::Reference::Item { target } },
        submission: Some(submission), ..
    } if target.session_id == child && submission.original_mode == InputMode::Inject));
    assert!(is_pending(&app, progress.input_item_id).await);

    let bot_host = app.collaboration(bot, request.input_item_id).await.unwrap();
    bot_host
        .followup(
            OperationId::new(),
            child,
            AgentTask {
                input: format!("child:{}", request.input_item_id).into(),
                request_id: Some(request.input_item_id),
            },
        )
        .await
        .unwrap();
    tokio::time::timeout(WAIT, app.drain(bot))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), calls + 1);
    assert_eq!(model.spawns.lock().unwrap().len(), 1);
    assert_eq!(model.replies.lock().unwrap().len(), 2);
    assert!(!is_pending(&app, progress.input_item_id).await);
    assert_eq!(app.session(bot).await.unwrap().queued, 0);
    assert_eq!(app.session(bot).await.unwrap().bot_enabled, Some(true));
    assert!(model
        .report_inputs
        .lock()
        .unwrap()
        .iter()
        .all(|text| request_ids(text) == Some(vec![request.input_item_id])));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_child_report_uses_the_selected_parent_branch_and_original_request_route() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::holding_children());
    let app = open(dir.path(), model.clone()).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let owner = create_bot(&app, project.id, "Receiver").await;
    let (account, version) = qq_account(&app, owner).await;
    let request = receive_qq(
        &app,
        &account,
        &version,
        channel_input(
            "c2c:trusted",
            "switched-branch",
            "trusted",
            "delegate before switching",
        ),
    )
    .await;
    let bot = app.item(request.input_item_id).await.unwrap().session_id;
    wait_for_spawns(&model, 1).await;
    wait_for_idle(&app, bot).await;
    let original = app.session(bot).await.unwrap();
    let completed = app
        .export_history(bot)
        .await
        .unwrap()
        .into_iter()
        .find(|(turn, _)| {
            matches!(
                turn.state,
                TurnState::Finished {
                    result: TurnResult::Stopped(StopReason::EndTurn),
                    ..
                }
            )
        })
        .unwrap()
        .0;
    let branch = BranchId::new();
    app.fork(
        bot,
        branch,
        Some(ash_core::TurnCursor::EndOfTurn {
            turn_id: completed.id,
        }),
        original.session.revision,
    )
    .await
    .unwrap();
    assert_ne!(branch, original.session.selected_branch_id);
    assert_eq!(
        app.session(bot).await.unwrap().session.selected_branch_id,
        branch
    );
    model.release(request.input_item_id);
    tokio::time::timeout(WAIT, app.drain(bot))
        .await
        .unwrap()
        .unwrap();
    let queued = app.queue_page(bot, branch, None).await.unwrap();
    let report_id = queued
        .items
        .iter()
        .find_map(|item| match &item.body {
            ItemPreview::Message {
                source: crate::MessageSourcePreview::AgentFinished { .. },
                ..
            } => Some(item.id),
            _ => None,
        })
        .unwrap();
    let report = app.item(report_id).await.unwrap();
    assert_eq!(app.turn(report.turn_id).await.unwrap().branch_id, branch);
    assert!(
        matches!(&report.body, ItemBody::Message { submission: Some(submission), .. } if submission.original_mode == InputMode::Followup)
    );
    assert_eq!(
        request_ids(&message_text(&report)),
        Some(vec![request.input_item_id])
    );
    assert!(is_pending(&app, report_id).await);
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), 2);
    assert!(!app.session(bot).await.unwrap().dispatch_enabled);
    app.set_bot_enabled(owner, true).await.unwrap();
    let delivery = wait_for_delivery(&app, bot, request.input_item_id).await;
    tokio::time::timeout(WAIT, app.drain(bot))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delivery.input_id, request.input_item_id);
    assert_eq!(delivery.text, format!("reply:{}", request.input_item_id));
    assert_eq!(
        app.turn(app.item(report_id).await.unwrap().turn_id)
            .await
            .unwrap()
            .branch_id,
        branch
    );
    assert_eq!(model.spawns.lock().unwrap().len(), 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn restart_keeps_a_persisted_queued_report_disabled_until_enabled() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::holding_final());
    let (app, owner, bot, request) =
        stopped_bot_with_queued_report(dir.path(), model.clone()).await;
    assert!(app.session(bot).await.unwrap().queued >= 1);
    app.shutdown().await.unwrap();

    let restarted = open(dir.path(), model.clone()).await;
    let bots = restarted.bots().await.unwrap();
    assert_eq!(bots.len(), 1);
    assert!(!bots[0].configuration.enabled);
    let view = restarted.session(bot).await.unwrap();
    assert!(!view.dispatch_enabled);
    assert!(view.queued >= 1);
    let calls = model.bot_calls.load(Ordering::SeqCst);
    restarted.drain(bot).await.unwrap();
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), calls);
    assert!(restarted.deliveries(Some(bot)).await.unwrap().is_empty());

    restarted.set_bot_enabled(owner, true).await.unwrap();
    let delivery = wait_for_delivery(&restarted, bot, request).await;
    assert_eq!(delivery.text, format!("reply:{request}"));
    assert!(model.bot_calls.load(Ordering::SeqCst) > calls);
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn restart_starts_already_queued_work_for_an_enabled_bot() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::holding_final());
    let (app, owner, bot, request) =
        stopped_bot_with_queued_report(dir.path(), model.clone()).await;
    assert!(app.session(bot).await.unwrap().queued > 0);
    app.shutdown().await.unwrap();
    // Seed the persisted enabled + pending snapshot without dispatching it in
    // the previous host. Reopening the Runtime is the trigger under test.
    let store = crate::storage::Store::open(dir.path()).await.unwrap();
    store.set_bot_enabled(owner, true).await.unwrap();
    store.close().await.unwrap();
    let restarted = open(dir.path(), model).await;
    let delivery = wait_for_delivery(&restarted, bot, request).await;
    assert_eq!(delivery.text, format!("reply:{request}"));
    assert!(restarted.bot(owner).await.unwrap().configuration.enabled);
    restarted.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn resource_discovery_does_not_hold_runtime_commands() {
    use std::io::Write;
    let directory = tempfile::tempdir().unwrap();
    let app = Arc::new(open(directory.path(), Arc::new(Scripted::new())).await);
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let path = directory.path().join("extensions.json");
    assert!(std::process::Command::new("mkfifo")
        .arg(&path)
        .status()
        .unwrap()
        .success());
    let (opened, reading) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        let _ = opened.send(());
        wait.recv().unwrap();
        file.write_all(b"{}").unwrap();
    });
    let scan_app = app.clone();
    let scan = tokio::spawn(async move { scan_app.bot_resources(Some(project.id)).await });
    tokio::time::timeout(WAIT, reading).await.unwrap().unwrap();
    let responsive = tokio::time::timeout(Duration::from_secs(1), app.projects()).await;
    release.send(()).unwrap();
    scan.await.unwrap().unwrap();
    writer.join().unwrap();
    app.shutdown().await.unwrap();
    assert!(
        responsive.is_ok(),
        "resource IO must not block the Runtime command loop"
    );
}

#[tokio::test]
async fn verified_account_auto_creates_once_and_queues_the_first_message() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::new());
    let app = open(dir.path(), model).await;
    let owner = SessionId::new();
    let bot = app
        .create_bot(CreateBot {
            id: owner,
            config: BotConfiguration {
                name: "Accounts".into(),
                model: None,
                profile: crate::BotProfile::builtin().unwrap(),
                allowed_projects: vec![],
                enabled: false,
            },
        })
        .await
        .unwrap();
    let account = crate::BotAutoAccount {
        bot_id: owner,
        transport: ChannelTransport::Qq {
            app_id: "auto-test-account".into(),
        },
    };
    let account_id = account.transport.account_id().unwrap();
    let mut input = ChannelInput {
        external_id: "first".into(),
        conversation: "c2c:alice".into(),
        sender: "alice".into(),
        reply_context: None,
        input: Input::user("the first message"),
    };
    let accept = |version: Option<String>, input: ChannelInput| {
        app.receive_from_account(account.clone(), version, input, "同名用户".into())
    };
    assert!(accept(None, input.clone()).await.unwrap().is_none());
    app.save_bot_auto_account(account.clone(), Some("test-secret".into()))
        .await
        .unwrap();
    let version = app
        .channel_credential_versions()
        .await
        .unwrap()
        .remove(&account_id);
    assert!(accept(Some("stale".into()), input.clone())
        .await
        .unwrap()
        .is_none());
    for invalid in ["group:not-a-private-chat", "c2c:bob"] {
        assert!(accept(
            version.clone(),
            ChannelInput {
                conversation: invalid.into(),
                ..input.clone()
            }
        )
        .await
        .unwrap()
        .is_none());
    }
    let (first, retry) = tokio::join!(
        accept(version.clone(), input.clone()),
        accept(version.clone(), input.clone())
    );
    let first = first.unwrap().unwrap();
    let retry = retry.unwrap().unwrap();
    assert_eq!(first.input_item_id, retry.input_item_id);
    assert_ne!(first.fresh, retry.fresh);
    let view = app.bot(owner).await.unwrap();
    let [thread] = view.threads.as_slice() else {
        panic!("expected one private session");
    };
    assert_eq!(
        app.workspace(thread.session_id).await.unwrap().id,
        bot.workspace.id
    );
    assert!(thread.last_received_at.is_some());
    assert_eq!(
        app.session(thread.session_id)
            .await
            .unwrap()
            .session
            .title
            .as_deref(),
        Some("同名用户")
    );
    let binding = app
        .channels()
        .await
        .unwrap()
        .into_iter()
        .find(|channel| channel.id == thread.channel_id)
        .unwrap();
    assert_eq!(binding.conversation, input.conversation);
    input.external_id = "follow-up".into();
    assert!(
        accept(version.clone(), input.clone())
            .await
            .unwrap()
            .unwrap()
            .fresh
    );
    assert_eq!(app.bot(owner).await.unwrap().threads.len(), 1);
    let old_thread = app.session(thread.session_id).await.unwrap().session;
    app.delete_session(old_thread.id, old_thread.revision)
        .await
        .unwrap();
    assert!(app.bot(owner).await.unwrap().threads.is_empty());
    assert_eq!(
        app.channel_credential_versions()
            .await
            .unwrap()
            .get(&account_id),
        version.as_ref()
    );
    input.external_id = "after-session-deletion".into();
    let reopened = accept(version.clone(), input.clone())
        .await
        .unwrap()
        .unwrap();
    assert!(reopened.fresh);
    let recreated = app.bot(owner).await.unwrap();
    assert_eq!(recreated.threads.len(), 1);
    assert_ne!(recreated.threads[0].session_id, old_thread.id);
    assert_eq!(
        app.item(reopened.input_item_id).await.unwrap().session_id,
        recreated.threads[0].session_id
    );
    let bob = ChannelInput {
        conversation: "c2c:bob".into(),
        sender: "bob".into(),
        ..input.clone()
    };
    assert!(accept(version.clone(), bob).await.unwrap().unwrap().fresh);
    assert_eq!(app.bot(owner).await.unwrap().threads.len(), 2);
    input.external_id = "after-removal".into();
    app.delete_bot_auto_account(owner, account_id)
        .await
        .unwrap();
    assert!(accept(version, input).await.unwrap().is_none());
    assert_eq!(app.bot(owner).await.unwrap().threads.len(), 2);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn weixin_login_rotates_credentials_without_changing_owner() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Arc::new(Scripted::new())).await;
    let owner = SessionId::new();
    let other_bot = SessionId::new();
    for id in [owner, other_bot] {
        app.create_bot(CreateBot {
            id,
            config: BotConfiguration {
                name: "Weixin fixture".into(),
                model: None,
                profile: crate::BotProfile::builtin().unwrap(),
                allowed_projects: vec![],
                enabled: false,
            },
        })
        .await
        .unwrap();
    }
    let id = "fixture-weixin";
    let account = app
        .save_weixin_login(owner, id.into(), "fixture-first".into())
        .await
        .unwrap();
    let version = app.channel_credential_versions().await.unwrap();
    assert_eq!(
        app.save_weixin_login(owner, id.into(), "fixture-rotated".into())
            .await
            .unwrap(),
        account
    );
    assert_ne!(app.channel_credential_versions().await.unwrap(), version);
    assert!(matches!(
        app.save_weixin_login(other_bot, id.into(), "fixture-conflict".into())
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert_eq!(app.bot_auto_accounts().await.unwrap(), vec![account]);
    app.shutdown().await.unwrap();
}
