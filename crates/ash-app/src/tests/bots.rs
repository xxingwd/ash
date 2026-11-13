use super::open;
use crate::{
    App, BotConfiguration, ChannelConfiguration, ChannelDelivery, ChannelInput, ChannelTransport,
    CreateBot, DeliveryOutcome, DeliveryState,
};
use ash_agent::Profile;
use ash_core::{
    AppError, AshError, BranchId, Input, InputOrigin, MessageId, ModelClient, ModelEvent,
    ModelRequest, ModelStream, ProtocolError, SessionId, StopReason, ToolCallId,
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
            final_started: Arc::new(Notify::new()),
            final_release: Arc::new(Notify::new()),
        }
    }
    fn release(&self, id: MessageId) {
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
            for required in ["spawn_agent", "bot_reply"] {
                assert!(names.iter().any(|name| name == required), "{names:?}");
            }
            for excluded in ["wait_agent", "bash", "edit", "write"] {
                assert!(!names.iter().any(|name| name == excluded), "{names:?}");
            }
            self.bot_tools.lock().unwrap().push(names);
            if calls.iter().any(|call| call.name == "spawn_agent") {
                if self.hold_final {
                    let started = self.final_started.clone();
                    let release = self.final_release.clone();
                    return Ok(Box::pin(
                        futures::stream::once(async move {
                            started.notify_one();
                            release.notified().await;
                            Ok(ModelEvent::Text("delegated".into()))
                        })
                        .chain(futures::stream::iter([Ok(
                            ModelEvent::Stop(StopReason::EndTurn),
                        )])),
                    ));
                }
                return Ok(self.finish("delegated"));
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
            for required in ["spawn_agent", "bot_reply"] {
                assert!(names.iter().any(|name| name == required), "{names:?}");
            }
            for excluded in ["wait_agent", "bash", "edit", "write"] {
                assert!(!names.iter().any(|name| name == excluded), "{names:?}");
            }
            self.bot_tools.lock().unwrap().push(names);
            self.report_inputs.lock().unwrap().push(text.clone());
            if calls.iter().any(|call| call.name == "bot_reply") {
                return Ok(self.finish("acknowledged"));
            }
            let request_id = requests[0];
            let args = json!({
                "request_id": request_id,
                "message": format!("reply:{request_id}"),
            });
            self.replies.lock().unwrap().push(args.clone());
            return Ok(Box::pin(futures::stream::iter([
                Ok(tool("bot_reply", args)),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])));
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

fn request_id(text: &str) -> Option<MessageId> {
    let start = text.find("<request request_id=\"")? + "<request request_id=\"".len();
    let rest = &text[start..];
    let end = rest.find('"')?;
    rest[..end].parse().ok()
}

fn request_ids(text: &str) -> Option<Vec<MessageId>> {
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
            project_id,
            config: BotConfiguration {
                name: name.into(),
                profile: Profile::builtin("bot").unwrap(),
                model: Some("p/m".into()),
                enabled: true,
            },
        })
        .await
        .unwrap();
    assert!(view.enabled);
    bot
}

async fn bind_local_channel(app: &App, bot: SessionId, id: &str, conversation: &str) {
    app.save_channel(ChannelConfiguration {
        id: id.into(),
        name: id.to_uppercase(),
        bot_id: bot,
        transport: ChannelTransport::Local,
        conversation: conversation.into(),
        allowed_senders: vec!["trusted".into()],
        enabled: true,
    })
    .await
    .unwrap();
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

async fn wait_for_delivery(app: &App, bot: SessionId, input: MessageId) -> ChannelDelivery {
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
            if app.session(bot).await.unwrap().active_message_id.is_none() {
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
        project_id: project.id,
        config: BotConfiguration {
            name: "Original".into(),
            profile: Profile::builtin("bot").unwrap(),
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
        !replay.enabled,
        "retrying creation must not undo restart pause"
    );
    assert_eq!(replay.session.bot_enabled, Some(false));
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
        profile: Profile::builtin("bot").unwrap(),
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
    let bot = create_bot(&app, project.id, "Receiver").await;
    bind_local_channel(&app, bot, "local", "conversation").await;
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
    assert!(paused.active_message_id.is_none());

    let request = app
        .receive_channel(
            "local".into(),
            channel_input(
                "conversation",
                "branch-paused",
                "trusted",
                "wait for resume",
            ),
        )
        .await
        .unwrap();
    assert!(request.fresh);
    app.drain(bot).await.unwrap();
    let queued = app.session(bot).await.unwrap();
    assert_eq!(queued.bot_enabled, Some(true));
    assert!(!queued.dispatch_enabled);
    assert_eq!(queued.queued, 1);
    assert!(app.message(request.message_id).await.unwrap().is_pending());
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), 0);

    let updated = app
        .update_bot(
            bot,
            BotConfiguration {
                name: "Renamed while paused".into(),
                profile: Profile::builtin("bot").unwrap(),
                model: Some("p/m".into()),
                enabled: true,
            },
            queued.session.revision,
        )
        .await
        .unwrap();
    assert!(updated.enabled);
    assert_eq!(
        updated.session.session.revision,
        queued.session.revision + 1
    );
    app.drain(bot).await.unwrap();
    let still_paused = app.session(bot).await.unwrap();
    assert_eq!(still_paused.bot_enabled, Some(true));
    assert!(!still_paused.dispatch_enabled);
    assert_eq!(still_paused.queued, 1);
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), 0);
    assert!(app.deliveries(Some(bot)).await.unwrap().is_empty());

    app.set_bot_enabled(bot, true).await.unwrap();
    let delivery = wait_for_delivery(&app, bot, request.message_id).await;
    assert_eq!(delivery.text, format!("reply:{}", request.message_id));
    app.drain(bot).await.unwrap();
    assert_eq!(app.session(bot).await.unwrap().queued, 0);
    assert_eq!(model.spawns.lock().unwrap().len(), 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn enabling_a_bot_through_configuration_resumes_queued_channel_input() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::new());
    let app = open(dir.path(), model.clone()).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let bot = create_bot(&app, project.id, "Receiver").await;
    bind_local_channel(&app, bot, "local", "conversation").await;
    app.set_bot_enabled(bot, false).await.unwrap();
    let request = app
        .receive_channel(
            "local".into(),
            channel_input("conversation", "disabled", "trusted", "wait for enable"),
        )
        .await
        .unwrap();
    assert!(request.fresh);
    app.drain(bot).await.unwrap();
    let disabled = app.session(bot).await.unwrap();
    assert_eq!(disabled.bot_enabled, Some(false));
    assert!(!disabled.dispatch_enabled);
    assert_eq!(disabled.queued, 1);
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), 0);

    let enabled = app
        .update_bot(
            bot,
            BotConfiguration {
                name: "Receiver".into(),
                profile: Profile::builtin("bot").unwrap(),
                model: Some("p/m".into()),
                enabled: true,
            },
            disabled.session.revision,
        )
        .await
        .unwrap();
    assert!(enabled.enabled);
    assert_eq!(enabled.session.bot_enabled, Some(true));
    assert_eq!(
        enabled.session.session.revision,
        disabled.session.revision + 1
    );
    let delivery = wait_for_delivery(&app, bot, request.message_id).await;
    assert_eq!(delivery.text, format!("reply:{}", request.message_id));
    app.drain(bot).await.unwrap();
    assert_eq!(app.session(bot).await.unwrap().queued, 0);
    assert_eq!(model.spawns.lock().unwrap().len(), 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_configuration_always_validates_new_profile_semantics() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Arc::new(Scripted::new())).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let mut profile = serde_json::to_value(Profile::builtin("bot").unwrap()).unwrap();
    profile.as_object_mut().unwrap().remove("strict_tools");
    let request = CreateBot {
        id: SessionId::new(),
        project_id: project.id,
        config: BotConfiguration {
            name: "Strict".into(),
            profile: serde_json::from_value(profile.clone()).unwrap(),
            model: None,
            enabled: false,
        },
    };
    let view = app.create_bot(request.clone()).await.unwrap();
    assert_eq!(
        serde_json::to_value(view.session.session.config.profile.unwrap()).unwrap()["strict_tools"],
        true
    );
    profile["instructions"] = json!("   ");
    let mut invalid = request;
    invalid.id = SessionId::new();
    invalid.config.profile = serde_json::from_value(profile).unwrap();
    assert!(matches!(
        app.create_bot(invalid).await,
        Err(AshError::Config(_))
    ));
    assert_eq!(app.bots().await.unwrap().len(), 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_delegates_concurrent_requests_and_answers_out_of_order_reports() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::holding_children());
    let app = open(dir.path(), model.clone()).await;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let bot = create_bot(&app, project.id, "Receiver").await;
    bind_local_channel(&app, bot, "local", "conversation").await;
    let channels = app.channels().await.unwrap();
    assert_eq!(channels.len(), 1);
    assert!(channels
        .iter()
        .all(|channel| channel.bot_id == bot && channel.transport == ChannelTransport::Local));

    let first = app
        .receive_channel(
            "local".into(),
            channel_input("conversation", "a-1", "trusted", "first request"),
        )
        .await
        .unwrap();
    let second = app
        .receive_channel(
            "local".into(),
            channel_input("conversation", "b-1", "trusted", "second request"),
        )
        .await
        .unwrap();
    assert!(first.fresh);
    assert!(second.fresh);
    let first_message = app.message(first.message_id).await.unwrap();
    assert!(matches!(
        first_message.origin(),
        Some(InputOrigin::Channel { channel_id, sender })
            if channel_id == "local" && sender == "trusted"
    ));
    assert_eq!(first_message.input_content().text(), "first request");
    let second_message = app.message(second.message_id).await.unwrap();
    assert!(matches!(
        second_message.origin(),
        Some(InputOrigin::Channel { channel_id, sender })
            if channel_id == "local" && sender == "trusted"
    ));
    assert_eq!(second_message.input_content().text(), "second request");

    wait_for_spawns(&model, 2).await;
    wait_for_children(&app, bot, 2).await;
    let spawns = model.spawns.lock().unwrap().clone();
    assert_eq!(spawns.len(), 2);
    for request_id in [first.message_id, second.message_id] {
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
        for required in ["bot_reply", "spawn_agent"] {
            assert!(names.iter().any(|name| name == required), "{names:?}");
        }
        for excluded in ["wait_agent", "bash", "edit", "write"] {
            assert!(!names.iter().any(|name| name == excluded), "{names:?}");
        }
    }

    assert!(app.deliveries(Some(bot)).await.unwrap().is_empty());
    model.release(second.message_id);
    let second_delivery = wait_for_delivery(&app, bot, second.message_id).await;
    assert_eq!(second_delivery.state, DeliveryState::Pending);
    assert_eq!(second_delivery.text, format!("reply:{}", second.message_id));
    assert!(app
        .deliveries(Some(bot))
        .await
        .unwrap()
        .iter()
        .all(|delivery| delivery.input_id != first.message_id));
    assert!(model
        .report_inputs
        .lock()
        .unwrap()
        .iter()
        .any(|text| text.contains(&format!("<requests request_ids=\"{}\"", second.message_id))));

    model.release(first.message_id);
    let first_delivery = wait_for_delivery(&app, bot, first.message_id).await;
    assert_eq!(first_delivery.text, format!("reply:{}", first.message_id));
    assert_eq!(model.spawns.lock().unwrap().len(), 2);
    assert_eq!(model.replies.lock().unwrap().len(), 2);
    assert_eq!(
        *model.completions.lock().unwrap(),
        [second.message_id.to_string(), first.message_id.to_string()]
    );
    let bot_inputs = model.bot_inputs.lock().unwrap().clone();
    for request_id in [first.message_id, second.message_id] {
        assert!(bot_inputs.iter().any(|text| {
            text.contains(&format!("<request request_id=\"{request_id}\">"))
                && text.contains("<channel_message channel=\"local\" sender=\"trusted\">")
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
    let bot = create_bot(&app, project.id, "Receiver").await;
    bind_local_channel(&app, bot, "local", "conversation").await;
    let request = app
        .receive_channel(
            "local".into(),
            channel_input("conversation", "delete-1", "trusted", "start child"),
        )
        .await
        .unwrap();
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
                .find(|view| {
                    view.session.parent_id == Some(bot) && view.active_message_id.is_some()
                })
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
        app.session(child.session.id)
            .await
            .unwrap()
            .active_message_id,
        child.active_message_id
    );
    let root = app.session(bot).await.unwrap();
    assert!(root.active_message_id.is_some());
    tokio::time::timeout(WAIT, app.delete_bot(bot, root.session.revision))
        .await
        .unwrap()
        .unwrap();
    for id in [bot, child.session.id] {
        assert!(matches!(
            app.session(id).await,
            Err(AshError::App(AppError::NotFound))
        ));
    }
    assert!(matches!(
        app.message(request.message_id).await,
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
    let bot = create_bot(&app, project.id, "Receiver").await;
    bind_local_channel(&app, bot, "local", "conversation").await;
    let request = app
        .receive_channel(
            "local".into(),
            channel_input("conversation", "message-1", "trusted", "retry me"),
        )
        .await
        .unwrap();
    let pending = wait_for_delivery(&app, bot, request.message_id).await;
    wait_for_idle(&app, bot).await;
    let bot_calls = model.bot_calls.load(Ordering::SeqCst);
    let child_calls = model.child_calls.load(Ordering::SeqCst);
    let spawns = model.spawns.lock().unwrap().len();

    let (claimed, channel) = app.claim_delivery().await.unwrap().unwrap();
    assert_eq!(claimed.id, pending.id);
    assert_eq!(channel.transport, ChannelTransport::Local);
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
    let bot = create_bot(&app, project.id, "Receiver").await;
    bind_local_channel(&app, bot, "local", "conversation").await;
    let original = channel_input("conversation", "same-event", "trusted", "original");
    let first = app
        .receive_channel("local".into(), original.clone())
        .await
        .unwrap();
    assert!(first.fresh);
    wait_for_delivery(&app, bot, first.message_id).await;
    wait_for_idle(&app, bot).await;
    let bot_calls = model.bot_calls.load(Ordering::SeqCst);
    let child_calls = model.child_calls.load(Ordering::SeqCst);
    let spawns = model.spawns.lock().unwrap().len();
    let children = app.sessions(None, Some(bot)).await.unwrap().len();

    let duplicate = app
        .receive_channel("local".into(), original.clone())
        .await
        .unwrap();
    assert!(!duplicate.fresh);
    assert_eq!(duplicate.message_id, first.message_id);
    app.drain(bot).await.unwrap();
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), bot_calls);
    assert_eq!(model.child_calls.load(Ordering::SeqCst), child_calls);
    assert_eq!(model.spawns.lock().unwrap().len(), spawns);
    assert_eq!(app.deliveries(Some(bot)).await.unwrap().len(), 1);
    assert_eq!(app.sessions(None, Some(bot)).await.unwrap().len(), children);

    let mut changed = original.clone();
    changed.input = Input::user("changed payload");
    assert!(matches!(
        app.receive_channel("local".into(), changed).await,
        Err(AshError::App(AppError::Conflict))
    ));
    let mut changed = original.clone();
    changed.sender = "other".into();
    assert!(matches!(
        app.receive_channel("local".into(), changed).await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), bot_calls);
    assert_eq!(app.deliveries(Some(bot)).await.unwrap().len(), 1);
    app.shutdown().await.unwrap();
}

async fn stopped_bot_with_queued_report(
    dir: &Path,
    model: Arc<Scripted>,
) -> (App, SessionId, MessageId) {
    let app = open(dir, model.clone()).await;
    let project = app.create_project(dir.into(), None).await.unwrap();
    let bot = create_bot(&app, project.id, "Receiver").await;
    bind_local_channel(&app, bot, "local", "conversation").await;
    let request = app
        .receive_channel(
            "local".into(),
            channel_input("conversation", "stop-event", "trusted", "finish after stop"),
        )
        .await
        .unwrap();
    tokio::time::timeout(WAIT, model.final_started.notified())
        .await
        .unwrap();
    wait_for_queued(&app, bot, 1).await;
    app.stop(bot).await.unwrap();
    model.final_release.notify_one();
    wait_for_idle(&app, bot).await;
    (app, bot, request.message_id)
}

#[tokio::test]
async fn stop_between_child_completion_and_report_does_not_resume_the_bot() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::holding_final());
    let (app, bot, _request) = stopped_bot_with_queued_report(dir.path(), model.clone()).await;
    let queued_channel = app
        .receive_channel(
            "local".into(),
            channel_input(
                "conversation",
                "paused-event",
                "trusted",
                "queued while paused",
            ),
        )
        .await
        .unwrap();
    assert!(queued_channel.fresh);
    let bots = app.bots().await.unwrap();
    assert_eq!(bots.len(), 1);
    assert!(!bots[0].enabled);
    let view = app.session(bot).await.unwrap();
    assert!(!view.dispatch_enabled);
    assert!(view.queued >= 1);
    let snapshot = app.read_session(bot).await.unwrap();
    assert_eq!(
        snapshot.queue_range_id.as_deref().is_some(),
        view.queued > 0
    );
    let queued = snapshot
        .messages
        .iter()
        .filter(|message| message.queue_order().is_some())
        .collect::<Vec<_>>();
    assert!(queued.iter().any(|message| {
        message.id == queued_channel.message_id
            && matches!(
                &message.state,
                ash_core::MessageState::Input {
                    origin: InputOrigin::Channel { .. },
                    delivery: ash_core::Delivery::Queued,
                    ..
                }
            )
    }));
    assert!(!snapshot
        .communications
        .entries
        .iter()
        .any(|entry| entry.id == queued_channel.message_id));
    assert!(app.deliveries(Some(bot)).await.unwrap().is_empty());
    assert!(model.report_inputs.lock().unwrap().is_empty());
    let calls = model.bot_calls.load(Ordering::SeqCst);
    app.drain(bot).await.unwrap();
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), calls);
    assert!(app.deliveries(Some(bot)).await.unwrap().is_empty());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn restart_keeps_a_persisted_queued_report_disabled_until_enabled() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::holding_final());
    let (app, bot, request) = stopped_bot_with_queued_report(dir.path(), model.clone()).await;
    assert!(app.session(bot).await.unwrap().queued >= 1);
    app.shutdown().await.unwrap();

    let restarted = open(dir.path(), model.clone()).await;
    let bots = restarted.bots().await.unwrap();
    assert_eq!(bots.len(), 1);
    assert!(!bots[0].enabled);
    let view = restarted.session(bot).await.unwrap();
    assert!(!view.dispatch_enabled);
    assert!(view.queued >= 1);
    let calls = model.bot_calls.load(Ordering::SeqCst);
    restarted.drain(bot).await.unwrap();
    assert_eq!(model.bot_calls.load(Ordering::SeqCst), calls);
    assert!(restarted.deliveries(Some(bot)).await.unwrap().is_empty());

    restarted.set_bot_enabled(bot, true).await.unwrap();
    let delivery = wait_for_delivery(&restarted, bot, request).await;
    assert_eq!(delivery.text, format!("reply:{request}"));
    assert!(model.bot_calls.load(Ordering::SeqCst) > calls);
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
    let scan = tokio::spawn(async move { scan_app.bot_resources(project.id).await });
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
