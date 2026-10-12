use crate::{AgentArgs, AgentControl, ListArgs, Listing, MessageArgs, RemoveArgs};
use ash_agent::{Agent, AgentConfig, Profile, Runtime, Session};
use ash_core::{
    CancellationToken, ModelClient, ModelEvent, ModelId, ModelRequest, ModelStream, ProtocolError,
    SessionInput, StopReason, ToolContext,
};
use futures::StreamExt;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::TempDir;
use tokio::sync::Semaphore;

struct Model {
    requests: Arc<Mutex<Vec<String>>>,
    gate: Arc<Semaphore>,
}
impl ModelClient for Model {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let text = request.context.current().unwrap().0.text();
        self.requests.lock().unwrap().push(text.clone());
        if text == "hold parent" {
            return Ok(Box::pin(futures::stream::pending()));
        }
        let child = text.starts_with("<agent_message") && text.contains("\"name\":\"root\"");
        let gate = self.gate.clone();
        Ok(Box::pin(
            futures::stream::once(async move {
                if child {
                    let permit = gate.acquire().await.unwrap();
                    permit.forget();
                }
                Ok(ModelEvent::Text(if child {
                    format!("done: {text}")
                } else {
                    "root handled".into()
                }))
            })
            .chain(futures::stream::once(async {
                Ok(ModelEvent::Stop(StopReason::EndTurn))
            })),
        ))
    }
}

fn config() -> AgentConfig {
    Agent::new(ModelId::new("test"), Vec::new())
        .with_profile(Profile::builtin("default").unwrap())
        .unwrap()
        .config()
}

pub(crate) async fn setup(
    permits: usize,
) -> (
    TempDir,
    AgentControl,
    Session,
    Arc<Semaphore>,
    Arc<Mutex<Vec<String>>>,
) {
    let directory = TempDir::new().unwrap();
    let gate = Arc::new(Semaphore::new(permits));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = Arc::new(Model {
        requests: requests.clone(),
        gate: gate.clone(),
    });
    let runtime = Runtime::new(model, directory.path(), |config, _| {
        Agent::new(config.model.clone(), Vec::new()).configure(config)
    });
    let control = AgentControl::new(runtime, vec![config()]).unwrap();
    let session = control.runtime().start(&config()).unwrap();
    session.history().await.unwrap();
    (directory, control, session, gate, requests)
}

pub(crate) fn context(session: &Session) -> ToolContext {
    ToolContext {
        identity: session.identity(),
        cancellation: CancellationToken::new(),
        deadline: None,
    }
}

pub(crate) async fn child(control: &AgentControl, root: &Session, prompt: Option<&str>) -> Session {
    let created = control
        .create(
            context(root),
            AgentArgs {
                profile: "default".into(),
                prompt: prompt.map(str::to_string),
            },
        )
        .await
        .unwrap();
    assert!(created.created);
    assert!(created.start_error.is_none());
    control
        .child_session(root.identity(), created.info.id)
        .unwrap()
}

async fn drain(control: &AgentControl, root: &Session) {
    tokio::time::timeout(Duration::from_secs(5), control.drain(root))
        .await
        .unwrap()
        .unwrap();
}

pub(crate) async fn shutdown(control: &AgentControl, root: &Session) {
    root.close().await.unwrap();
    control.close(root.id()).await.unwrap();
}

#[tokio::test]
async fn wait_observes_targets_instead_of_parent_messages_and_can_be_cancelled() {
    let (_directory, control, root, gate, _) = setup(0).await;
    let active = root.submit("hold parent").await.unwrap();
    let child = child(&control, &root, Some("work")).await;
    let tools = control.tools().unwrap();
    let wait = tools
        .iter()
        .find(|tool| tool.name() == "wait_agent")
        .unwrap();
    for args in [
        serde_json::json!({"agents":[]}),
        serde_json::json!({"agents":["unknown"]}),
    ] {
        assert!(wait.execute(context(&root), args).await.is_err());
    }
    let ctx = context(&root);
    let cancelled = ctx.cancellation.clone();
    let operation = wait.execute(ctx, serde_json::json!({}));
    tokio::pin!(operation);
    assert!(futures::poll!(&mut operation).is_pending());
    root.submit("ordinary input").await.unwrap();
    assert!(futures::poll!(&mut operation).is_pending());
    cancelled.cancel();
    assert!(matches!(
        operation.await,
        Err(ash_core::ToolError::Cancelled)
    ));
    assert_eq!(root.snapshot().queued_turns, 1);
    let operation = wait.execute(context(&root), serde_json::json!({}));
    tokio::pin!(operation);
    assert!(futures::poll!(&mut operation).is_pending());
    gate.add_permits(1);
    let output = tokio::time::timeout(Duration::from_secs(5), operation)
        .await
        .unwrap()
        .unwrap();
    assert!(output.messages.is_empty());
    let result: serde_json::Value = serde_json::from_str(&output.text).unwrap();
    assert_eq!(result["agents"][0]["message_status"], "no_messages");
    assert_eq!(result["agents"][0]["id"], child.id().to_string());
    assert_eq!(output.turn_control, ash_core::TurnControl::Continue);
    assert_eq!(root.snapshot().queued_turns, 1);
    active.cancel();
    drain(&control, &root).await;
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn wait_tool_commits_messages_and_continues_the_same_turn() {
    struct WaitModel(std::sync::atomic::AtomicUsize);
    impl ModelClient for WaitModel {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let index = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if index == 1 {
                let output = request.context.current().unwrap().1[0]
                    .tool_calls()
                    .next()
                    .unwrap()
                    .result
                    .as_ref()
                    .unwrap();
                assert!(output.text.contains("no_messages"));
            }
            let event = if index == 0 {
                ModelEvent::ToolCall {
                    id: ash_core::ToolCallId::from_provider("wait-1"),
                    name: "wait_agent".into(),
                    arguments: "{}".into(),
                }
            } else {
                ModelEvent::Text("continued".into())
            };
            Ok(Box::pin(futures::stream::iter([
                Ok(event),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }
    let directory = TempDir::new().unwrap();
    let model = Arc::new(WaitModel(std::sync::atomic::AtomicUsize::new(0)));
    let runtime = Runtime::new(model.clone(), directory.path(), |config, _| {
        Agent::new(config.model.clone(), Vec::new()).configure(config)
    });
    let control = AgentControl::new(runtime, vec![config()]).unwrap();
    let root = control.runtime().start(&config()).unwrap();
    let _child = child(&control, &root, None).await;
    let turn = root
        .submit("wait for stopped child")
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(
        turn.result,
        ash_core::TurnResult::Stopped(StopReason::EndTurn)
    );
    assert_eq!(turn.steps.len(), 2);
    assert_eq!(turn.visible_text().as_deref(), Some("continued"));
    assert_eq!(root.snapshot().stats.turns, 1);
    assert_eq!(model.0.load(std::sync::atomic::Ordering::SeqCst), 2);
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn ordinary_child_completion_sends_no_automatic_report() {
    let (_directory, control, root, _, _) = setup(1).await;
    let _child = child(&control, &root, Some("inspect")).await;
    drain(&control, &root).await;
    assert_eq!(root.snapshot().stats.turns, 0);
    assert!(root
        .history()
        .await
        .unwrap()
        .conversation
        .turns()
        .is_empty());
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn failed_child_execution_is_reported_and_parent_can_continue() {
    struct FailureModel;

    impl ModelClient for FailureModel {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let input = request.context.current().unwrap().0.text();
            if input == "fail child" {
                return Ok(Box::pin(futures::stream::iter([Err(
                    ProtocolError::InvalidRequest("child model failed".into()),
                )])));
            }
            let text = if input.contains("<system_notification>") {
                "parent received the child failure"
            } else {
                "parent continued after the child failure"
            };
            Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text(text.into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }

    let directory = TempDir::new().unwrap();
    let runtime = Runtime::new(Arc::new(FailureModel), directory.path(), |config, _| {
        Agent::new(config.model.clone(), Vec::new()).configure(config)
    });
    let control = AgentControl::new(runtime, vec![config()]).unwrap();
    let root = control.runtime().start(&config()).unwrap();
    let child = child(&control, &root, None).await;

    let failed = child
        .submit("fail child")
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert!(matches!(
        failed.result,
        ash_core::TurnResult::Failed(ref error) if error.contains("child model failed")
    ));

    drain(&control, &root).await;
    let history = root.history().await.unwrap();
    assert_eq!(history.conversation.turns().len(), 1);
    assert!(history.conversation.turns()[0]
        .items()
        .filter_map(ash_core::Item::text)
        .any(|text| text.contains("parent received the child failure")));
    let SessionInput::System {
        agent,
        status,
        diagnostic,
    } = &history.conversation.turns()[0].input
    else {
        panic!("parent should receive a system diagnostic");
    };
    assert_eq!(*status, ash_core::ExecutionStatus::Failed);
    assert_eq!(agent.session_id, child.id());
    assert!(diagnostic.contains("Agent failed:") && diagnostic.contains("child model failed"));

    let continued = root
        .submit("continue after failure")
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert!(continued
        .items()
        .filter_map(ash_core::Item::text)
        .any(|text| text.contains("parent continued after the child failure")));
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn identical_explicit_messages_wake_the_parent_as_independent_inputs() {
    let (_directory, control, root, _, _) = setup(1).await;
    let child = child(&control, &root, None).await;
    for _ in 0..2 {
        control
            .message(
                context(&child),
                MessageArgs {
                    agent_id: root.id(),
                    message: "same".into(),
                },
            )
            .await
            .unwrap();
    }
    drain(&control, &root).await;
    let history = root.history().await.unwrap();
    assert_eq!(history.conversation.turns().len(), 2);
    assert_ne!(
        history.conversation.turns()[0].id,
        history.conversation.turns()[1].id
    );
    for turn in history.conversation.turns() {
        let SessionInput::Agent { sender, input } = &turn.input else {
            panic!("agent message");
        };
        assert_eq!(sender.session_id, child.id());
        assert_eq!(input.text(), "same");
    }
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn busy_parent_accepts_explicit_messages_beyond_the_old_capacity() {
    let (_directory, control, root, _, _) = setup(0).await;
    let active = root.submit("hold parent").await.unwrap();
    root.history().await.unwrap();
    for index in 0..130 {
        root.submit(format!("queued {index}")).await.unwrap();
    }
    let child = child(&control, &root, None).await;
    let accepted = control
        .message(
            context(&child),
            MessageArgs {
                agent_id: root.id(),
                message: "finished".into(),
            },
        )
        .await
        .unwrap();
    assert!(accepted.accepted);
    assert_eq!(root.snapshot().queued_turns, 131);
    active.cancel();
    drain(&control, &root).await;
    assert_eq!(root.snapshot().stats.turns, 132);
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn messages_use_the_child_fifo_and_never_replace_running_work() {
    let (_directory, control, root, gate, requests) = setup(0).await;
    let child = child(&control, &root, Some("first")).await;
    control
        .message(
            context(&root),
            MessageArgs {
                agent_id: child.id(),
                message: "second".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(child.snapshot().queued_turns, 1);
    gate.add_permits(2);
    drain(&control, &root).await;
    let history = child.history().await.unwrap();
    assert_eq!(history.conversation.turns().len(), 2);
    assert!(history.conversation.turns()[0]
        .input
        .text()
        .contains("first"));
    assert!(history.conversation.turns()[1]
        .input
        .text()
        .contains("second"));
    assert!(history
        .conversation
        .turns()
        .iter()
        .all(|turn| matches!(turn.result, ash_core::TurnResult::Stopped(_))));
    {
        let requests = requests.lock().unwrap();
        let tasks = requests
            .iter()
            .filter(|text| text.starts_with("<agent_message"))
            .collect::<Vec<_>>();
        assert!(tasks[0].contains("first"));
        assert!(tasks[1].contains("second"));
    }
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn closed_parent_drops_failure_notifications_without_marking_collaboration_unavailable() {
    let (_directory, control, root, _, _) = setup(0).await;
    root.submit("initial").await.unwrap().wait().await.unwrap();
    let child = child(&control, &root, Some("hold parent")).await;
    let observed = child.observe().await.unwrap();
    if observed.history.snapshot.phase.current_turn().is_none() {
        let mut events = observed.events;
        let started = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = events.next().await {
                if matches!(event, Ok(ash_core::SessionEvent::Started { .. })) {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap();
        assert!(started);
    }
    let id = root.id();
    root.close().await.unwrap();
    child.cancel_current().await.unwrap();
    let changes = child.changes();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let changed = changes.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if child.snapshot().stats.turns == 1
                && child.snapshot().phase == ash_core::SessionPhase::Idle
            {
                break;
            }
            changed.await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        child.snapshot().last_result,
        Some(ash_core::ExecutionStatus::Cancelled)
    );
    assert_eq!(root.snapshot().stats.turns, 1);
    assert!(control.drain(&root).await.is_err());
    assert_eq!(
        control.view(&root).collaboration.unwrap().lifecycle,
        ash_core::CollaborationLifecycle::Open
    );
    assert!(control
        .list(context(&root), ListArgs { agent_id: None })
        .await
        .is_ok());
    control.close(id).await.unwrap();
    let resumed = control.runtime().resume(id).await.unwrap().unwrap();
    resumed.history().await.unwrap();
    drain(&control, &resumed).await;
    assert_eq!(resumed.snapshot().stats.turns, 1);
    assert_eq!(
        control
            .child_session(resumed.identity(), child.id())
            .unwrap()
            .history()
            .await
            .unwrap()
            .conversation
            .turns()
            .len(),
        1
    );
    shutdown(&control, &resumed).await;
}

#[tokio::test]
async fn report_persistence_failure_still_marks_collaboration_unavailable() {
    let (directory, control, root, _, _) = setup(1).await;
    let child = child(&control, &root, None).await;
    // The parent's first accepted input must fail to open its journal.
    std::fs::create_dir(directory.path().join(format!("{}.jsonl", root.id()))).unwrap();
    let active = child.submit("hold parent").await.unwrap();
    child.history().await.unwrap();
    active.cancel();
    let turn = active.wait().await.unwrap();
    assert_eq!(turn.result, ash_core::TurnResult::Cancelled);
    assert_eq!(
        control.view(&root).collaboration.unwrap().lifecycle,
        ash_core::CollaborationLifecycle::Unavailable
    );
    assert!(control
        .list(context(&root), ListArgs { agent_id: None })
        .await
        .is_err());
    assert!(control.drain(&root).await.is_err());
    control.close(root.id()).await.unwrap();
}

#[tokio::test]
async fn cancellation_settles_only_the_current_child_input() {
    let (_directory, control, root, gate, _) = setup(0).await;
    let child = child(&control, &root, Some("first")).await;
    control
        .message(
            context(&root),
            MessageArgs {
                agent_id: child.id(),
                message: "second".into(),
            },
        )
        .await
        .unwrap();
    child.cancel_current().await.unwrap();
    gate.add_permits(1);
    drain(&control, &root).await;
    let history = child.history().await.unwrap();
    assert_eq!(history.conversation.turns().len(), 2);
    assert_eq!(
        history.conversation.turns()[0].result,
        ash_core::TurnResult::Cancelled
    );
    assert!(matches!(
        history.conversation.turns()[1].result,
        ash_core::TurnResult::Stopped(_)
    ));
    assert_eq!(root.snapshot().stats.turns, 1);
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn shutdown_keeps_queued_child_work_for_restore() {
    let (_directory, control, root, gate, _) = setup(0).await;
    root.submit("initial").await.unwrap().wait().await.unwrap();
    let child = child(&control, &root, Some("first")).await;
    control
        .message(
            context(&root),
            MessageArgs {
                agent_id: child.id(),
                message: "second".into(),
            },
        )
        .await
        .unwrap();
    let root_id = root.id();
    let child_id = child.id();
    shutdown(&control, &root).await;
    assert_eq!(child.snapshot().queued_turns, 1);
    gate.add_permits(1);
    let resumed = control.runtime().resume(root_id).await.unwrap().unwrap();
    resumed.history().await.unwrap();
    drain(&control, &resumed).await;
    let child = control.child_session(resumed.identity(), child_id).unwrap();
    let history = child.history().await.unwrap();
    assert_eq!(history.conversation.turns().len(), 2);
    assert_eq!(
        history.conversation.turns()[0].result,
        ash_core::TurnResult::Cancelled
    );
    assert!(history.conversation.turns()[1]
        .input
        .text()
        .contains("second"));
    assert_eq!(resumed.snapshot().stats.turns, 1);
    shutdown(&control, &resumed).await;
}

#[tokio::test]
async fn remove_rejects_queued_or_undelivered_work() {
    let (_directory, control, root, gate, _) = setup(0).await;
    let child = child(&control, &root, Some("work")).await;
    assert!(control
        .remove(
            context(&root),
            RemoveArgs {
                agent_id: child.id()
            }
        )
        .await
        .is_err());
    gate.add_permits(1);
    drain(&control, &root).await;
    control
        .remove(
            context(&root),
            RemoveArgs {
                agent_id: child.id(),
            },
        )
        .await
        .unwrap();
    assert!(control.child_session(root.identity(), child.id()).is_err());
    assert!(child.is_closed());
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn only_root_has_collaboration_and_wait_tools() {
    let (_directory, control, root, _gate, _) = setup(1).await;
    let child = child(&control, &root, None).await;
    let runtime = control.runtime();
    let names = |identity| {
        runtime
            .initialize(&config(), identity)
            .unwrap()
            .tools()
            .map(|tool| tool.name().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(root.identity()),
        ["wait_agent", "agent", "message", "agent_status", "remove"]
    );
    assert_eq!(names(child.identity()), ["message"]);
    assert!(control
        .list(context(&child), ListArgs { agent_id: None })
        .await
        .is_err());
    let Listing::Children { agents, .. } = control
        .list(context(&root), ListArgs { agent_id: None })
        .await
        .unwrap()
    else {
        panic!("children");
    };
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].queued, 0);
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn dropping_control_closes_child_actors_and_releases_writers() {
    let (directory, control, root, _gate, _) = setup(0).await;
    let child = child(&control, &root, Some("work")).await;
    let mut events = child.events();
    root.close().await.unwrap();
    drop(control);
    tokio::time::timeout(Duration::from_secs(5), async {
        while events.next().await.is_some() {}
    })
    .await
    .unwrap();
    assert!(child.is_closed());
    let runtime = Runtime::new(
        Arc::new(Model {
            requests: Arc::new(Mutex::new(Vec::new())),
            gate: Arc::new(Semaphore::new(1)),
        }),
        directory.path(),
        |config, _| Agent::new(config.model.clone(), Vec::new()).configure(config),
    );
    let restored = runtime
        .restore_children(&[child.identity()])
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(restored.snapshot().stats.turns, 1);
    restored.close().await.unwrap();
}

#[tokio::test]
async fn unpublished_creation_is_rolled_back_and_can_retry() {
    let (directory, control, root, _gate, _) = setup(0).await;
    crate::store::faults::fail_after(
        directory.path(),
        crate::store::faults::Phase::BeforePublish,
        0,
    );
    assert!(control
        .create(
            context(&root),
            AgentArgs {
                profile: "default".into(),
                prompt: None
            }
        )
        .await
        .is_err());
    assert!(control.view(&root).collaboration.unwrap().agents.is_empty());
    let child = child(&control, &root, None).await;
    assert!(!child.is_closed());
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn published_creation_reports_uncertain_durability_without_starting_work() {
    let (directory, control, root, _gate, requests) = setup(0).await;
    crate::store::faults::fail_after(
        directory.path(),
        crate::store::faults::Phase::AfterPublish,
        0,
    );
    let created = control
        .create(
            context(&root),
            AgentArgs {
                profile: "default".into(),
                prompt: Some("work".into()),
            },
        )
        .await
        .unwrap();
    assert!(created.created);
    assert!(created.start_error.is_some());
    assert!(requests.lock().unwrap().is_empty());
    assert_eq!(
        control.view(&root).collaboration.unwrap().lifecycle,
        ash_core::CollaborationLifecycle::Unavailable
    );
    assert!(control
        .message(
            context(&root),
            MessageArgs {
                agent_id: created.info.id,
                message: "retry".into()
            }
        )
        .await
        .is_err());
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn unpublished_removal_keeps_the_node_when_restoration_fails() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let directory = TempDir::new().unwrap();
    let fail = Arc::new(AtomicBool::new(false));
    let fail_init = fail.clone();
    let runtime = Runtime::new(
        Arc::new(Model {
            requests: Default::default(),
            gate: Arc::new(Semaphore::new(0)),
        }),
        directory.path(),
        move |config, identity| {
            if !identity.is_root() && fail_init.load(Ordering::SeqCst) {
                return Err(ash_core::AshError::Config("restore failed".into()));
            }
            Agent::new(config.model.clone(), Vec::new()).configure(config)
        },
    );
    let control = AgentControl::new(runtime, vec![config()]).unwrap();
    let root = control.runtime().start_async(&config()).await.unwrap();
    let child = child(&control, &root, None).await;
    fail.store(true, Ordering::SeqCst);
    crate::store::faults::fail_after(
        directory.path(),
        crate::store::faults::Phase::BeforePublish,
        0,
    );
    let error = control
        .remove(
            context(&root),
            RemoveArgs {
                agent_id: child.id(),
            },
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("restore failed"));
    let saved = crate::store::load(directory.path(), root.id())
        .await
        .unwrap()
        .unwrap();
    assert!(saved.nodes.contains_key(&child.id()));
    let view = control.view(&root).collaboration.unwrap();
    assert_eq!(
        view.lifecycle,
        ash_core::CollaborationLifecycle::Unavailable
    );
    assert_eq!(view.agents.len(), 1);
    assert_eq!(view.agents[0].info.identity.id(), child.id());
    assert!(control.child_session(root.identity(), child.id()).is_err());
    fail.store(false, Ordering::SeqCst);
    control.restore(root.identity()).await.unwrap();
    assert!(!control
        .child_session(root.identity(), child.id())
        .unwrap()
        .is_closed());
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn independent_roots_progress_while_another_root_is_saving() {
    let (directory, control, first, _gate, _) = setup(0).await;
    let second = control.runtime().start(&config()).unwrap();
    second.history().await.unwrap();
    let (entered, release) = crate::store::faults::pause_next_publish(directory.path(), first.id());
    let other = control.clone();
    let ctx = context(&first);
    let task = tokio::spawn(async move {
        other
            .create(
                ctx,
                AgentArgs {
                    profile: "default".into(),
                    prompt: None,
                },
            )
            .await
    });
    entered.await.unwrap();
    let created = tokio::time::timeout(
        Duration::from_secs(1),
        control.create(
            context(&second),
            AgentArgs {
                profile: "default".into(),
                prompt: None,
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(created.created);
    assert!(control
        .view(&first)
        .collaboration
        .unwrap()
        .agents
        .is_empty());
    release.send(()).unwrap();
    task.await.unwrap().unwrap();
    shutdown(&control, &first).await;
    shutdown(&control, &second).await;
}

#[tokio::test]
async fn default_wait_fixes_targets_and_consumes_only_their_messages_in_order() {
    let (_directory, control, root, gate, _) = setup(0).await;
    let active = root.submit("hold parent").await.unwrap();
    let first = child(&control, &root, Some("first")).await;
    let second = child(&control, &root, Some("second")).await;
    let operation = control.wait_agents(context(&root), crate::WaitArgs { agents: None });
    tokio::pin!(operation);
    assert!(futures::poll!(&mut operation).is_pending());
    let later = child(&control, &root, Some("later")).await;
    for (sender, message) in [
        (&first, "first message"),
        (&later, "unselected"),
        (&second, "second message"),
    ] {
        control
            .message(
                context(sender),
                MessageArgs {
                    agent_id: root.id(),
                    message: message.into(),
                },
            )
            .await
            .unwrap();
    }
    root.submit("user input").await.unwrap();
    assert!(futures::poll!(&mut operation).is_pending());
    gate.add_permits(2);
    let output = tokio::time::timeout(Duration::from_secs(5), operation)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        output
            .messages
            .iter()
            .map(SessionInput::text)
            .collect::<Vec<_>>(),
        ["first message", "second message"]
    );
    assert_eq!(root.snapshot().queued_turns, 2);
    let states: serde_json::Value = serde_json::from_str(&output.text).unwrap();
    assert_eq!(states["agents"].as_array().unwrap().len(), 2);
    assert!(states["agents"]
        .as_array()
        .unwrap()
        .iter()
        .all(|agent| agent["message_status"] == "received"));
    assert!(later.snapshot().phase.is_active());
    let repeated = control
        .wait_agents(
            context(&root),
            crate::WaitArgs {
                agents: Some(vec![first.id().to_string(), first.id().to_string()]),
            },
        )
        .await
        .unwrap();
    assert!(repeated.messages.is_empty());
    let states: serde_json::Value = serde_json::from_str(&repeated.text).unwrap();
    assert_eq!(states["agents"].as_array().unwrap().len(), 1);
    assert_eq!(states["agents"][0]["message_status"], "no_messages");
    // These direct calls have no committed tool Step: cancellation restores reservations.
    active.cancel();
    gate.add_permits(1);
    drain(&control, &root).await;
    assert_eq!(root.snapshot().stats.turns, 5);
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn closed_targets_return_their_terminal_state_without_waiting_for_messages() {
    let (_directory, control, root, _, _) = setup(0).await;
    let active = root.submit("hold parent").await.unwrap();
    let child = child(&control, &root, None).await;
    child.close().await.unwrap();
    let output = control
        .wait_agents(context(&root), crate::WaitArgs { agents: None })
        .await
        .unwrap();
    let states: serde_json::Value = serde_json::from_str(&output.text).unwrap();
    assert_eq!(states["agents"][0]["state"], "closed");
    assert_eq!(states["agents"][0]["message_status"], "no_messages");
    active.cancel();
    active.wait().await.unwrap();
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn waiting_deadline_leaves_pending_messages_untouched() {
    let (_directory, control, root, _, _) = setup(0).await;
    let active = root.submit("hold parent").await.unwrap();
    let child = child(&control, &root, Some("work")).await;
    control
        .message(
            context(&child),
            MessageArgs {
                agent_id: root.id(),
                message: "pending".into(),
            },
        )
        .await
        .unwrap();
    let mut ctx = context(&root);
    ctx.deadline = Some(std::time::Instant::now());
    assert!(matches!(
        control
            .wait_agents(ctx, crate::WaitArgs { agents: None })
            .await,
        Err(ash_core::ToolError::DeadlineExceeded)
    ));
    assert_eq!(root.snapshot().queued_turns, 1);
    active.cancel();
    active.wait().await.unwrap();
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn child_message_tool_uses_parent_address_and_retains_its_stable_sender() {
    let (_directory, control, root, _, _) = setup(1).await;
    let child = child(&control, &root, None).await;
    let runtime = control.runtime();
    let agent = runtime
        .initialize(&child.configuration().await.unwrap(), child.identity())
        .unwrap();
    let message = agent.tools().find(|tool| tool.name() == "message").unwrap();
    let accepted = message
        .execute(
            context(&child),
            serde_json::json!({"agent":"parent", "message":"hello"}),
        )
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&accepted.text).unwrap();
    assert_eq!(value, serde_json::json!({"agent":"parent","accepted":true}));
    assert!(message
        .execute(
            context(&child),
            serde_json::json!({"agent":"other", "message":"no"})
        )
        .await
        .is_err());
    drain(&control, &root).await;
    let history = root.history().await.unwrap();
    let SessionInput::Agent { sender, .. } = &history.conversation.turns()[0].input else {
        panic!("agent message");
    };
    assert_eq!(sender.session_id, child.id());
    shutdown(&control, &root).await;
}
