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
        let child = text.starts_with("<agent_message");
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

async fn setup(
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

fn context(session: &Session) -> ToolContext {
    ToolContext {
        identity: session.identity(),
        cancellation: CancellationToken::new(),
        deadline: None,
    }
}

async fn child(control: &AgentControl, root: &Session, prompt: Option<&str>) -> Session {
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

async fn shutdown(control: &AgentControl, root: &Session) {
    root.close().await.unwrap();
    control.close(root.id()).await.unwrap();
}

#[tokio::test]
async fn child_result_automatically_starts_an_idle_parent() {
    let (_directory, control, root, _gate, _) = setup(1).await;
    let child = child(&control, &root, Some("inspect")).await;
    drain(&control, &root).await;
    let history = root.history().await.unwrap();
    assert_eq!(history.conversation.turns().len(), 1);
    let SessionInput::ChildResult { agent, result } = &history.conversation.turns()[0].input else {
        panic!("child result input");
    };
    assert_eq!(result.id.session, child.id());
    assert_eq!(
        agent,
        &control.view(&root).collaboration.unwrap().agents[0]
            .info
            .name
    );
    assert!(result.text.contains("inspect"));
    assert_eq!(child.snapshot().pending_results, 0);
    assert_eq!(history.snapshot.stats.turns, 1);
    shutdown(&control, &root).await;
}

#[tokio::test]
async fn full_parent_queue_retains_the_child_result_until_capacity_returns() {
    let (_directory, control, root, _gate, _) = setup(0).await;
    let active = root
        .submit(SessionInput::Agent {
            sender: root.identity(),
            input: "blocked".into(),
        })
        .await
        .unwrap();
    root.history().await.unwrap();
    for index in 0..63 {
        root.submit(format!("queued {index}")).await.unwrap();
    }
    let child = child(&control, &root, None).await;
    child
        .submit("finished")
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(child.snapshot().pending_results, 1);
    assert_eq!(root.snapshot().queued_turns, 63);
    active.cancel();
    drain(&control, &root).await;
    assert_eq!(child.snapshot().pending_results, 0);
    assert_eq!(root.snapshot().stats.turns, 65);
    let history = root.history().await.unwrap();
    assert_eq!(
        history
            .conversation
            .turns()
            .iter()
            .filter(|turn| matches!(turn.input, SessionInput::ChildResult { .. }))
            .count(),
        1
    );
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
async fn closed_parent_retains_results_until_explicit_resume() {
    let (_directory, control, root, gate, _) = setup(0).await;
    root.submit("initial").await.unwrap().wait().await.unwrap();
    let child = child(&control, &root, Some("finish later")).await;
    let id = root.id();
    root.close().await.unwrap();
    gate.add_permits(1);
    let changes = child.changes();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let changed = changes.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if child.snapshot().pending_results == 1 {
                break;
            }
            changed.await;
        }
    })
    .await
    .unwrap();
    assert_eq!(root.snapshot().stats.turns, 1);
    let resumed = control.runtime().resume(id).await.unwrap().unwrap();
    resumed.history().await.unwrap();
    drain(&control, &resumed).await;
    assert_eq!(resumed.snapshot().stats.turns, 2);
    assert_eq!(child.snapshot().pending_results, 0);
    shutdown(&control, &resumed).await;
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
    assert_eq!(root.snapshot().stats.turns, 2);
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
    assert_eq!(resumed.snapshot().stats.turns, 3);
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
async fn only_root_has_the_four_collaboration_tools() {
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
        ["agent", "message", "list", "remove"]
    );
    assert!(names(child.identity()).is_empty());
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
    assert_eq!(restored.snapshot().pending_results, 1);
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
