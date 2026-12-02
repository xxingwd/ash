use super::*;
use std::time::Duration;
use tokio::time::timeout;

const DEADLINE: Duration = Duration::from_secs(5);

// The test owns the Runtime's receiver and controls acknowledgement and task exit
// separately, without relying on scheduler timing.
struct Fixture {
    _directory: tempfile::TempDir,
    app: App,
    controls: mpsc::Receiver<Queued>,
    exit: oneshot::Sender<Result<()>>,
}

async fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let config = Arc::new(AppConfig {
        data_dir: directory.path().to_owned(),
        ..Default::default()
    });
    let store = Store::open(&config.data_dir).await.unwrap();
    let (sender, _commands) = mpsc::channel(1);
    let (control, controls) = mpsc::channel(1);
    let bytes = Arc::new(Semaphore::new(1));
    let resources = Arc::new(Resources::new(
        config.clone(),
        sender.downgrade(),
        bytes.clone(),
        Harness::default(),
    ));
    let (exit, finish) = oneshot::channel();
    let executor = Handle::current();
    let task = executor.spawn(async move { finish.await.unwrap() });
    Fixture {
        _directory: directory,
        app: App {
            terminals: crate::terminal::Terminals::new(&config.data_dir),
            config,
            resources,
            catalog: Arc::new(parking_lot::RwLock::new(Catalog {
                selected: String::new(),
                models: Arc::new(Models::default()),
            })),
            store,
            instance_id: uuid::Uuid::new_v4(),
            sender,
            control,
            bytes,
            closing: AtomicBool::new(false),
            executor,
            task: Mutex::new(Some(task)),
        },
        controls,
        exit,
    }
}

async fn shutdown_command(controls: &mut mpsc::Receiver<Queued>) -> oneshot::Sender<Result<()>> {
    match timeout(DEADLINE, controls.recv()).await.unwrap() {
        Some(Queued {
            command: Command::Shutdown { reply },
            ..
        }) => reply,
        _ => panic!("shutdown did not reach the Runtime"),
    }
}

#[tokio::test]
async fn shutdown_is_sent_even_if_waiter_is_dropped_with_a_full_control_channel() {
    let Fixture {
        _directory,
        app,
        mut controls,
        exit,
    } = fixture().await;
    let (reply, _) = oneshot::channel();
    assert!(app
        .control
        .try_send(Queued {
            command: Command::TestFence { reply },
            _bytes: None,
        })
        .is_ok());
    {
        let shutdown = app.shutdown();
        tokio::pin!(shutdown);
        assert!(futures::poll!(shutdown.as_mut()).is_pending());
    }
    // Free the slot only after dropping the caller; do not start a second waiter.
    assert!(controls.try_recv().is_ok());
    let reply = shutdown_command(&mut controls).await;
    reply.send(Ok(())).unwrap();
    exit.send(Ok(())).unwrap();
    timeout(DEADLINE, app.shutdown()).await.unwrap().unwrap();
}

#[tokio::test]
async fn shutdown_retry_joins_runtime_after_first_waiter_dropped() {
    let Fixture {
        _directory,
        app,
        mut controls,
        exit,
    } = fixture().await;
    {
        let shutdown = app.shutdown();
        tokio::pin!(shutdown);
        assert!(futures::poll!(shutdown.as_mut()).is_pending());
        let reply = shutdown_command(&mut controls).await;
        reply.send(Ok(())).unwrap();
        assert!(futures::poll!(shutdown.as_mut()).is_pending());
    }

    let retry = app.shutdown();
    tokio::pin!(retry);
    assert!(futures::poll!(retry.as_mut()).is_pending());
    exit.send(Err(AppError::Conflict.into())).unwrap();
    assert!(matches!(
        timeout(DEADLINE, retry).await.unwrap(),
        Err(AshError::App(AppError::Conflict))
    ));
    app.store.close().await.unwrap();
}

#[tokio::test]
async fn read_snapshot_does_not_block_a_write_or_another_reader() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).await.unwrap();
    store
        .set_preference("snapshot".into(), "old".into())
        .await
        .unwrap();
    let value = |db: &rusqlite::Connection| {
        db.query_row(
            "SELECT value FROM preferences WHERE key='snapshot'",
            [],
            |row| row.get::<_, String>(0),
        )
    };
    let (started, waiting) = oneshot::channel();
    let (release, paused) = oneshot::channel();
    let reader = tokio::spawn({
        let store = store.clone();
        async move {
            store
                .read(move |db| {
                    let before = value(db).unwrap();
                    started.send(()).unwrap();
                    paused.blocking_recv().unwrap();
                    Ok((before, value(db).unwrap()))
                })
                .await
        }
    });
    timeout(DEADLINE, waiting).await.unwrap().unwrap();
    let concurrent = timeout(DEADLINE, async {
        store
            .set_preference("snapshot".into(), "new".into())
            .await
            .unwrap();
        store.read(move |db| Ok(value(db).unwrap())).await.unwrap()
    })
    .await;
    release.send(()).unwrap();
    assert_eq!(concurrent.unwrap(), "new");
    assert_eq!(reader.await.unwrap().unwrap(), ("old".into(), "old".into()));
    store.close().await.unwrap();
}

#[tokio::test]
async fn history_read_does_not_hold_another_sessions_commit_or_execution_finish() {
    use rusqlite::trace::{TraceEvent, TraceEventCodes};

    struct Model;
    impl ash_core::ModelClient for Model {
        fn stream(
            &self,
            _: ash_core::ModelRequest,
        ) -> std::result::Result<ash_core::ModelStream, ash_core::ProtocolError> {
            use ash_core::{ModelEvent, StopReason};
            Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text("finished while A was reading".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }

    type Gate = (oneshot::Sender<()>, oneshot::Receiver<()>);
    thread_local! {
        static HISTORY_ROW: std::cell::RefCell<Option<Gate>> = const { std::cell::RefCell::new(None) };
    }

    let directory = tempfile::tempdir().unwrap();
    let models = Models::from_config(serde_json::from_value(serde_json::json!({
        "providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}
    })).unwrap()).unwrap().with_client("fixture/model", Arc::new(Model)).unwrap();
    let app = App::open(
        AppConfig {
            data_dir: directory.path().join("data"),
            ..Default::default()
        },
        Arc::new(models),
    )
    .await
    .unwrap();
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let reader = SessionId::new();
    let recipient = SessionId::new();
    for session in [reader, recipient] {
        app.create_session(session, project.id, None, None)
            .await
            .unwrap();
    }
    let read_branch = app
        .session(reader)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let write_branch = app
        .session(recipient)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let (started, waiting) = oneshot::channel();
    let (release, paused) = oneshot::channel();
    let read = tokio::spawn({
        let store = app.store.clone();
        async move {
            store
                .read(move |db| {
                    HISTORY_ROW.set(Some((started, paused)));
                    db.trace_v2(
                        TraceEventCodes::SQLITE_TRACE_ROW,
                        Some(|event| {
                            if matches!(event, TraceEvent::Row(_)) {
                                if let Some((started, paused)) = HISTORY_ROW.take() {
                                    if started.send(()).is_ok() {
                                        let _ = paused.blocking_recv();
                                    }
                                }
                            }
                        }),
                    );
                    let page = crate::storage::turn_reads::history(
                        db,
                        read_branch,
                        crate::HistoryPosition::Latest,
                        crate::HistoryLimit::default(),
                    );
                    db.trace_v2(TraceEventCodes::empty(), None);
                    HISTORY_ROW.take();
                    page
                })
                .await
        }
    });
    timeout(DEADLINE, waiting).await.unwrap().unwrap();
    let item = ItemId::new();
    let committed = timeout(DEADLINE, async {
        app.inject(
            write_branch,
            item,
            "queued while history reads".into(),
            None,
        )
        .await
        .unwrap();
        let queued = app.queue_page(recipient, write_branch, None).await.unwrap();
        assert!(queued.items.iter().any(|entry| entry.id == item));
        app.followup(write_branch, ItemId::new(), "run".into(), None)
            .await
            .unwrap();
        app.drain(recipient).await.unwrap();
        let finished = app.session(recipient).await.unwrap();
        assert_eq!(finished.active_turn_id, None);
        assert!(matches!(
            finished.last_result,
            Some(ash_core::TurnResult::Stopped(ash_core::StopReason::EndTurn))
        ));
    })
    .await;
    release.send(()).unwrap();
    committed.unwrap();
    assert!(read.await.unwrap().unwrap().turns.is_empty());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn ordinary_reads_complete_while_runtime_and_writer_are_unavailable() {
    let Fixture {
        _directory,
        app,
        controls: _controls,
        exit,
    } = fixture().await;
    let session = crate::tests::store_root(&app.store, _directory.path()).await;
    let saved = app.store.session(session).await.unwrap();
    let goal = app
        .store
        .update_goal(
            session,
            0,
            crate::GoalAction::Create {
                content: "read only committed facts".into(),
            },
            None,
        )
        .await
        .unwrap();
    let item_id = ItemId::new();
    let input = Input {
        content: vec![ash_core::Content::Image {
            media_type: "image/png".into(),
            data: vec![1, 2, 3].into(),
        }],
    };
    let (item, _) = app
        .store
        .send_mode(
            saved.selected_branch_id,
            item_id,
            input,
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let live = ash_core::Part::new(ash_core::Part::assistant_message(
        ash_core::MessageContent::Image {
            media_type: "image/png".into(),
            data: vec![4, 5, 6].into(),
            alt: None,
        },
    ));
    let live_id = ItemId::from(uuid::Uuid::from(live.id));
    let mut parts = crate::active_parts::ActiveParts::default();
    parts.put(live, false).unwrap();
    app.store.active_parts.write().insert(
        session,
        (item.turn_id, Arc::new(parking_lot::Mutex::new(parts))),
    );
    let (started, entered) = oneshot::channel();
    let (release, released) = oneshot::channel();
    let store = app.store.clone();
    let blocked = tokio::spawn(async move {
        store
            .call(move |db| {
                let transaction = db.transaction().unwrap();
                transaction
                    .execute(
                        "UPDATE goals SET revision=revision+1 WHERE session_id=?1",
                        [session.to_string()],
                    )
                    .unwrap();
                let _ = started.send(());
                let _ = released.blocking_recv();
                Ok(())
            })
            .await
    });
    timeout(DEADLINE, entered).await.unwrap().unwrap();
    timeout(DEADLINE, async {
        assert_eq!(app.projects().await.unwrap()[0].id, saved.project_id);
        assert_eq!(
            app.listed_project(saved.project_id).await.unwrap().id,
            saved.project_id
        );
        assert_eq!(
            app.registered_workspace(_directory.path().into())
                .await
                .unwrap()
                .id,
            saved.project_id
        );
        let header = app.session(session).await.unwrap();
        assert_eq!(header.session.id, session);
        assert_eq!(header.session.selected_branch_id, saved.selected_branch_id);
        assert_eq!(header.queued, 1);
        let branches = app.session_branches(session).await.unwrap();
        assert_eq!(branches[0].id, saved.selected_branch_id);
        assert_eq!(app.session_collaboration(session).await.unwrap().len(), 1);
        assert_eq!(
            app.project_sessions(saved.project_id).await.unwrap().len(),
            1
        );
        assert_eq!(app.workspace(session).await.unwrap().id, saved.project_id);
        assert_eq!(app.goal(session).await.unwrap(), goal);
        assert_eq!(app.item(item_id).await.unwrap().id, item_id);
        assert_eq!(app.turn(item.turn_id).await.unwrap().id, item.turn_id);
        assert_eq!(
            app.inputs(session, vec![item_id]).await.unwrap()[0].id,
            item_id
        );
        assert_eq!(
            &*app.item_image(session, item_id, 0).await.unwrap().data,
            &[1, 2, 3]
        );
        assert_eq!(
            &*app.item_image(session, live_id, 0).await.unwrap().data,
            &[4, 5, 6]
        );
        assert!(matches!(
            app.item_image(session, live_id, 1).await,
            Err(AshError::App(AppError::NotFound))
        ));
    })
    .await
    .expect("ordinary reads must not wait for Runtime or the writer");
    release.send(()).unwrap();
    blocked.await.unwrap().unwrap();
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn project_reorder_commits_without_runtime_and_preserves_failure_and_shutdown() {
    let Fixture {
        _directory,
        app,
        controls: _controls,
        exit,
    } = fixture().await;
    let first = app
        .store
        .register_project(_directory.path().join("first"), None, None)
        .await
        .unwrap();
    let second = app
        .store
        .register_project(_directory.path().join("second"), None, None)
        .await
        .unwrap();
    // The fixture deliberately has no Runtime receiver; a queued business
    // command would fail rather than perform this write.
    timeout(DEADLINE, app.reorder_project(second.id, Some(first.id)))
        .await
        .unwrap()
        .unwrap();
    let ids = app
        .store
        .projects()
        .await
        .unwrap()
        .into_iter()
        .map(|project| project.id)
        .collect::<Vec<_>>();
    assert_eq!(ids, [second.id, first.id]);
    assert!(matches!(
        app.reorder_project(second.id, Some(ProjectId::new())).await,
        Err(AshError::App(AppError::NotFound))
    ));
    let ids = app
        .store
        .projects()
        .await
        .unwrap()
        .into_iter()
        .map(|project| project.id)
        .collect::<Vec<_>>();
    assert_eq!(ids, [second.id, first.id]);
    app.closing.store(true, Ordering::Release);
    assert!(matches!(
        app.reorder_project(first.id, None).await,
        Err(AshError::App(AppError::StorageUnavailable))
    ));
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn copy_commit_does_not_wait_for_runtime_mailbox_or_publish_on_replay() {
    let Fixture {
        _directory,
        mut app,
        controls: _controls,
        exit,
    } = fixture().await;
    let source = crate::tests::store_root(&app.store, _directory.path()).await;
    let destination = SessionId::new();
    let (sender, mut commands) = mpsc::channel(1);
    app.sender = sender;
    let (reply, _received) = oneshot::channel();
    assert!(app
        .sender
        .try_send(Queued {
            command: Command::TestFence { reply },
            _bytes: None,
        })
        .is_ok());

    timeout(DEADLINE, app.copy_session(source, destination))
        .await
        .unwrap()
        .unwrap();
    let saved = app.store.session(destination).await.unwrap();
    assert_eq!(saved.origin.unwrap().session_id, source);
    assert!(matches!(
        commands.try_recv().unwrap().command,
        Command::TestFence { .. }
    ));
    assert_eq!(
        app.store
            .input_changes
            .take_changed_sessions()
            .get(&destination),
        Some(&true)
    );
    app.copy_session(source, destination).await.unwrap();
    assert!(app.store.input_changes.take_changed_sessions().is_empty());
    assert!(commands.try_recv().is_err());
    exit.send(Ok(())).unwrap();
    app.store.close().await.unwrap();
}

fn install_fixture_model(app: &App) {
    *app.catalog.write() = Catalog {
        selected: "p/m".into(),
        models: Arc::new(
            Models::from_config(
                serde_json::from_value(serde_json::json!({
                    "providers": {"p": {"api_key": "test", "models": {
                        "m": {"protocol": "openai", "context_window": 200000}
                    }}}
                }))
                .unwrap(),
            )
            .unwrap(),
        ),
    };
}

#[tokio::test]
async fn collaboration_creation_commits_with_a_full_runtime_mailbox() {
    let Fixture {
        _directory,
        mut app,
        controls: _,
        exit,
    } = fixture().await;
    app.bytes = Arc::new(Semaphore::new(4096));
    install_fixture_model(&app);
    let (sender, mut commands) = mpsc::channel(1);
    app.sender = sender;
    let (reply, _) = oneshot::channel();
    assert!(app
        .sender
        .try_send(Queued {
            command: Command::TestFence { reply },
            _bytes: None
        })
        .is_ok());
    let owner = crate::tests::store_root(&app.store, _directory.path()).await;
    let branch = app.store.session(owner).await.unwrap().selected_branch_id;
    let source = ItemId::new();
    app.inject(branch, source, "source".into(), None)
        .await
        .unwrap();
    app.store.input_changes.take();
    let directory = tempfile::tempdir().unwrap();
    let project = app
        .store
        .register_project(directory.path().into(), None, None)
        .await
        .unwrap();
    let host = app.collaboration(owner, source).await.unwrap();
    let id = crate::OperationId::new();
    let request = crate::CreateAgent {
        name: "reviewer".into(),
        input: "review this".into(),
        profile: Some(crate::AgentProfile::Review),
        request_id: None,
    };
    let receipt = timeout(
        DEADLINE,
        host.create_in_workspace(id, request.clone(), project.id),
    )
    .await
    .unwrap()
    .unwrap();
    let child = app.store.session(receipt.agent_id).await.unwrap();
    assert_eq!(child.parent_id, Some(owner));
    assert_eq!(app.workspace(child.id).await.unwrap().id, project.id);
    assert_eq!(
        app.store.inbox(child.selected_branch_id).await.unwrap()[0].id,
        receipt.input_item_id
    );
    assert_eq!(app.store.input_changes.take().get(&child.id), Some(&true));

    // The replay uses the committed receipt even if preflight no longer succeeds.
    directory.close().unwrap();
    assert_eq!(
        timeout(DEADLINE, host.create_in_workspace(id, request, project.id))
            .await
            .unwrap()
            .unwrap(),
        receipt
    );
    assert!(app.store.input_changes.take().is_empty());
    assert!(matches!(
        commands.try_recv().unwrap().command,
        Command::TestFence { .. }
    ));
    assert!(commands.try_recv().is_err());
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn host_interrupt_commits_under_mailbox_pressure_and_replay_joins_its_own_stop() {
    use crate::{CreateAgent, OperationId};
    use ash_core::{TurnResult, Usage};

    let Fixture {
        _directory,
        mut app,
        controls,
        exit,
    } = fixture().await;
    app.bytes = Arc::new(Semaphore::new(4096));
    install_fixture_model(&app);
    let (sender, commands) = mpsc::channel(1);
    app.sender = sender;
    let (reply, _) = oneshot::channel();
    assert!(app
        .sender
        .try_send(Queued {
            command: Command::TestFence { reply },
            _bytes: None
        })
        .is_ok());
    let owner = crate::tests::store_root(&app.store, _directory.path()).await;
    let branch = app.store.session(owner).await.unwrap().selected_branch_id;
    let source = ItemId::new();
    app.inject(branch, source, "host source".into(), None)
        .await
        .unwrap();
    let host = app.collaboration(owner, source).await.unwrap();
    let child = host
        .create(
            OperationId::new(),
            CreateAgent {
                name: "child".into(),
                input: "task".into(),
                profile: None,
                request_id: None,
            },
        )
        .await
        .unwrap()
        .agent_id;
    let branch = app.store.session(child).await.unwrap().selected_branch_id;
    let (_, turn) = app
        .store
        .claim_dispatch(branch, None)
        .await
        .unwrap()
        .unwrap();
    let cancellation = app.store.execution_cancellation(turn.id);
    let operation = OperationId::new();
    let before = app.store.dispatch_state(child).await.unwrap();

    app.store.call(|c| {
        c.execute_batch("CREATE TEMP TRIGGER reject_interrupt BEFORE INSERT ON host_operations BEGIN SELECT RAISE(ABORT, 'test rollback'); END;").unwrap();
        Ok(())
    }).await.unwrap();
    assert!(timeout(DEADLINE, host.interrupt(operation, child))
        .await
        .unwrap()
        .is_err());
    assert!(!cancellation.is_cancelled());
    assert!(!app.store.control.read().scopes.contains(&child));
    assert_eq!(app.store.dispatch_state(child).await.unwrap(), before);
    app.store
        .call(|c| {
            c.execute_batch("DROP TRIGGER reject_interrupt").unwrap();
            Ok(())
        })
        .await
        .unwrap();

    {
        let interrupt = host.interrupt(operation, child);
        tokio::pin!(interrupt);
        assert!(futures::poll!(&mut interrupt).is_pending());
        timeout(DEADLINE, cancellation.cancelled()).await.unwrap();
        // Disconnect after the pause and its replay receipt have committed.
    }
    assert!(app.store.dispatch_state(child).await.unwrap().is_paused());
    assert!(!app.store.control.read().scopes.contains(&owner));
    let retry = host.interrupt(operation, child);
    tokio::pin!(retry);
    assert!(futures::poll!(&mut retry).is_pending());
    app.store.call(|_| Ok(())).await.unwrap();
    assert!(futures::poll!(&mut retry).is_pending());

    app.store
        .finish_execution(turn.id, TurnResult::Cancelled, Usage::default())
        .await
        .unwrap();
    app.store.retire_execution(turn.id);
    let runtime = Runtime::new(
        app.store.clone(),
        app.resources.clone(),
        app.catalog.clone(),
    );
    let runtime = tokio::spawn(runtime.run(commands, controls));
    timeout(DEADLINE, retry).await.unwrap().unwrap();
    let (reply, _) = oneshot::channel();
    app.control
        .send(Queued {
            command: Command::Shutdown { reply },
            _bytes: None,
        })
        .await
        .unwrap();
    timeout(DEADLINE, runtime).await.unwrap().unwrap().unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn host_wait_can_register_and_cancel_while_both_mailboxes_are_full() {
    let Fixture {
        _directory,
        mut app,
        controls: _controls,
        exit,
    } = fixture().await;
    app.bytes = Arc::new(Semaphore::new(4096));
    let (sender, _commands) = mpsc::channel(1);
    app.sender = sender;
    for mailbox in [&app.sender, &app.control] {
        let (reply, _) = oneshot::channel();
        assert!(mailbox
            .try_send(Queued {
                command: Command::TestFence { reply },
                _bytes: None
            })
            .is_ok());
    }
    let owner = crate::tests::store_root(&app.store, _directory.path()).await;
    let branch = app.store.session(owner).await.unwrap().selected_branch_id;
    let source = ItemId::new();
    app.inject(branch, source, "wait provenance".into(), None)
        .await
        .unwrap();
    let host = app.collaboration(owner, source).await.unwrap();
    let cancellation = ash_core::CancellationToken::new();
    let wait = host.wait(crate::WaitAgents::default(), cancellation.clone());
    tokio::pin!(wait);
    assert!(futures::poll!(&mut wait).is_pending());
    assert_eq!(app.store.pending_host_waits.lock().len(), 1);
    cancellation.cancel();
    assert!(matches!(
        timeout(DEADLINE, wait).await.unwrap(),
        Err(AshError::Cancelled)
    ));
    let mut runtime = Runtime::new(
        app.store.clone(),
        app.resources.clone(),
        app.catalog.clone(),
    );
    runtime.register_host_waits().await;
    assert!(runtime.host_waits.is_empty());
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn collaboration_delivery_commits_and_notifies_without_runtime_or_caller() {
    use crate::{AgentTask, OperationId};
    use ash_core::{InputMode, ItemId};
    let Fixture {
        _directory,
        mut app,
        controls: _,
        exit,
    } = fixture().await;
    app.bytes = Arc::new(Semaphore::new(4096));
    let owner = crate::tests::store_root(&app.store, _directory.path()).await;
    let root = app.store.session(owner).await.unwrap();
    let child = SessionId::new();
    let branch = ash_core::BranchId::new();
    let mut target = root.clone();
    target.id = child;
    target.parent_id = Some(owner);
    target.selected_branch_id = branch;
    app.store.create_session(target).await.unwrap();
    let source = ItemId::new();
    app.store
        .send_mode(
            root.selected_branch_id,
            source,
            "source".into(),
            None,
            None,
            InputMode::Inject,
        )
        .await
        .unwrap();
    app.store.input_changes.take();
    let host = timeout(DEADLINE, app.collaboration(owner, source))
        .await
        .unwrap()
        .unwrap();
    let operation = OperationId::new();
    let (entered, started) = oneshot::channel();
    let (release, paused) = oneshot::channel();
    let blocked = app.store.clone();
    let worker = tokio::spawn(async move {
        blocked
            .call(move |_| {
                entered.send(()).unwrap();
                paused.blocking_recv().unwrap();
                Ok(())
            })
            .await
            .unwrap()
    });
    started.await.unwrap();
    {
        let request = host.followup(
            operation,
            child,
            AgentTask {
                input: "delivered".into(),
                request_id: None,
            },
        );
        tokio::pin!(request);
        assert!(futures::poll!(request.as_mut()).is_pending());
    }
    let notification = app.store.input_changes.ready.notified();
    release.send(()).unwrap();
    worker.await.unwrap();
    timeout(DEADLINE, notification).await.unwrap();
    let committed = app.store.inbox(branch).await.unwrap();
    assert_eq!(
        committed.len(),
        1,
        "dropped caller must not cancel acceptance"
    );
    let receipt = timeout(
        DEADLINE,
        host.followup(
            operation,
            child,
            AgentTask {
                input: "delivered".into(),
                request_id: None,
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let items = app.store.inbox(branch).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, receipt.input_item_id);
    assert!(app.store.input_changes.take().contains_key(&child));
    app.store.control.write().branches.insert(child);
    assert!(matches!(
        host.inject(OperationId::new(), child, "barrier".into())
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    app.store.control.write().branches.remove(&child);
    app.store
        .set_dispatch_state(owner, crate::storage::DispatchState::Paused)
        .await
        .unwrap();
    assert!(matches!(
        host.followup(
            OperationId::new(),
            child,
            AgentTask {
                input: "paused".into(),
                request_id: None
            }
        )
        .await,
        Err(AshError::App(AppError::Busy))
    ));
    assert!(host
        .inject(OperationId::new(), child, "background".into())
        .await
        .is_ok());
    assert!(matches!(
        host.followup(
            operation,
            child,
            AgentTask {
                input: "different".into(),
                request_id: None
            }
        )
        .await,
        Err(AshError::App(AppError::Conflict))
    ));
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn send_commit_and_invalidation_survive_caller_disconnect_without_runtime() {
    let Fixture {
        _directory,
        mut app,
        controls: _,
        exit,
    } = fixture().await;
    app.bytes = Arc::new(Semaphore::new(1024));
    let id = crate::tests::store_root(&app.store, _directory.path()).await;
    let branch = app.store.session(id).await.unwrap().selected_branch_id;
    let item = ItemId::new();
    let (entered, started) = oneshot::channel();
    let (release, paused) = oneshot::channel();
    let store = app.store.clone();
    let worker = tokio::spawn(async move {
        store
            .call(move |_| {
                entered.send(()).unwrap();
                paused.blocking_recv().unwrap();
                Ok(())
            })
            .await
            .unwrap();
    });
    started.await.unwrap();
    {
        let send = app.followup(
            branch,
            item,
            "enqueued while runtime is unavailable".into(),
            None,
        );
        tokio::pin!(send);
        assert!(futures::poll!(send.as_mut()).is_pending());
    }
    release.send(()).unwrap();
    worker.await.unwrap();
    assert_eq!(app.store.inbox(branch).await.unwrap()[0].id, item);
    assert_eq!(app.store.input_changes.take().remove(&id), Some(false));
    timeout(
        DEADLINE,
        app.followup(
            branch,
            item,
            "enqueued while runtime is unavailable".into(),
            None,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(app.store.input_changes.take().is_empty());
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn observer_lifecycle_does_not_wait_for_runtime_mailboxes() {
    let Fixture {
        _directory,
        mut app,
        controls: _controls,
        exit,
    } = fixture().await;
    let session = crate::tests::store_root(&app.store, _directory.path()).await;
    let (sender, mut commands) = mpsc::channel(1);
    app.sender = sender;
    let (reply, _received) = oneshot::channel();
    app.sender
        .try_send(Queued {
            command: Command::TestFence { reply },
            _bytes: None,
        })
        .unwrap();
    let mut observer = timeout(DEADLINE, app.observer()).await.unwrap().unwrap();
    let scope = Scope::Session {
        session_id: session,
    };
    timeout(DEADLINE, app.subscribe(observer.id(), scope.clone()))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        app.subscribe(observer.id(), scope.clone()).await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        app.subscribe(
            observer.id(),
            Scope::Session {
                session_id: SessionId::new()
            }
        )
        .await,
        Err(AshError::App(AppError::NotFound))
    ));
    timeout(DEADLINE, app.unsubscribe(observer.id(), scope.clone()))
        .await
        .unwrap()
        .unwrap();
    timeout(DEADLINE, app.subscribe(observer.id(), scope))
        .await
        .unwrap()
        .unwrap();
    timeout(DEADLINE, app.release_observer(observer.id()))
        .await
        .unwrap()
        .unwrap();
    assert!(timeout(DEADLINE, observer.recv()).await.unwrap().is_none());
    assert!(matches!(
        commands.try_recv().unwrap().command,
        Command::TestFence { .. }
    ));
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn withdraw_commits_without_runtime_and_survives_a_dropped_waiter() {
    let Fixture {
        _directory,
        app,
        controls: _,
        exit,
    } = fixture().await;
    let session = crate::tests::store_root(&app.store, _directory.path()).await;
    let branch = app.store.session(session).await.unwrap().selected_branch_id;
    let item = ash_core::ItemId::new();
    app.store
        .send_mode(
            branch,
            item,
            "pending".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    app.store.input_changes.take();
    app.store.control.write().branches.insert(session);
    assert!(matches!(
        app.withdraw(session, item).await,
        Err(AshError::App(AppError::Busy))
    ));
    app.store.control.write().branches.remove(&session);
    let (entered, started) = oneshot::channel();
    let (release, paused) = oneshot::channel();
    let store = app.store.clone();
    let worker = tokio::spawn(async move {
        store
            .call(move |_| {
                entered.send(()).unwrap();
                paused.blocking_recv().unwrap();
                Ok(())
            })
            .await
            .unwrap()
    });
    started.await.unwrap();
    {
        let request = app.withdraw(session, item);
        tokio::pin!(request);
        assert!(futures::poll!(request.as_mut()).is_pending());
    }
    let notification = app.store.input_changes.ready.notified();
    release.send(()).unwrap();
    worker.await.unwrap();
    timeout(DEADLINE, notification).await.unwrap();
    let turn = app
        .store
        .turn(app.store.item(item).await.unwrap().turn_id)
        .await
        .unwrap();
    assert!(
        matches!(turn.state, ash_core::TurnState::Withdrawn { first_item, .. } if first_item == item)
    );
    timeout(DEADLINE, app.withdraw(session, item))
        .await
        .unwrap()
        .unwrap();
    assert!(app.store.input_changes.take().contains_key(&session));
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn deleting_session_revokes_scope_and_rejects_id_reuse() {
    let Fixture {
        _directory,
        app,
        controls: _controls,
        exit,
    } = fixture().await;
    let a = crate::tests::store_root(&app.store, _directory.path()).await;
    let b = crate::tests::store_root(&app.store, _directory.path()).await;
    let root_a = app.store.session(a).await.unwrap();
    let mut child = root_a.clone();
    child.id = SessionId::new();
    child.parent_id = Some(a);
    child.selected_branch_id = BranchId::new();
    app.store.create_session(child.clone()).await.unwrap();
    let mut observer = app.observer().await.unwrap();
    let scope = Scope::Session {
        session_id: child.id,
    };
    app.subscribe(observer.id(), scope.clone()).await.unwrap();
    app.store.delete_session(child.id).await.unwrap();
    let event = timeout(DEADLINE, observer.recv()).await.unwrap().unwrap();
    assert!(
        matches!(event, crate::Observed::Change { change, .. } if matches!(*change, crate::Change::SessionDeleted { session_id } if session_id == child.id))
    );
    child.root_id = b;
    child.parent_id = Some(b);
    child.selected_branch_id = BranchId::new();
    assert!(matches!(
        app.store.create_session(child.clone()).await,
        Err(AshError::App(AppError::NotFound))
    ));
    app.store.observers.lock().publish(
        crate::Change::SessionChanged { session_id: a },
        Some(&root_a),
    );
    assert!(observer.receiver.try_recv().is_err());
    assert!(matches!(
        app.subscribe(observer.id(), scope).await,
        Err(AshError::App(AppError::NotFound))
    ));
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn subscription_waiting_behind_delete_cannot_restore_deleted_scope() {
    let Fixture {
        _directory,
        app,
        controls: _controls,
        exit,
    } = fixture().await;
    let session = crate::tests::store_root(&app.store, _directory.path()).await;
    let mut observer = app.observer().await.unwrap();
    let id = observer.id();
    let scope = Scope::Session {
        session_id: session,
    };
    app.subscribe(id, scope.clone()).await.unwrap();
    // Hold the registry after deletion commits, so the writer must complete
    // deletion notification and revocation before it can process registration.
    let registry = app.store.observers.clone();
    let database = _directory.path().join("ash.sqlite3");
    let (locked, ready) = oneshot::channel();
    let (observed, committed) = oneshot::channel();
    let (release, released) = oneshot::channel();
    let holder = tokio::task::spawn_blocking(move || {
        let _guard = registry.lock();
        locked.send(()).unwrap();
        let probe = rusqlite::Connection::open(database).unwrap();
        let limit = std::time::Instant::now() + DEADLINE;
        loop {
            let exists: bool = probe
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1)",
                    [session.to_string()],
                    |r| r.get(0),
                )
                .unwrap();
            if !exists {
                break;
            }
            assert!(std::time::Instant::now() < limit, "delete did not commit");
            std::thread::sleep(Duration::from_millis(10));
        }
        observed.send(()).unwrap();
        released.blocking_recv().unwrap();
    });
    timeout(DEADLINE, ready).await.unwrap().unwrap();
    let deleting = app.store.clone();
    let deleted = tokio::spawn(async move { deleting.delete_session(session).await });
    timeout(DEADLINE, committed).await.unwrap().unwrap();
    let registration = app.subscribe(id, scope);
    tokio::pin!(registration);
    assert!(futures::poll!(registration.as_mut()).is_pending());
    release.send(()).unwrap();
    holder.await.unwrap();
    deleted.await.unwrap().unwrap();
    assert!(matches!(
        registration.await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert!(
        matches!(timeout(DEADLINE, observer.recv()).await.unwrap(), Some(crate::Observed::Change { change, .. }) if matches!(*change, crate::Change::SessionDeleted { session_id } if session_id == session))
    );
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn rejected_compaction_does_not_commit_model_resolution() {
    let Fixture {
        _directory,
        mut app,
        exit,
        ..
    } = fixture().await;
    app.bytes = Arc::new(Semaphore::new(4096));
    install_fixture_model(&app);
    let id = crate::tests::store_root(&app.store, _directory.path()).await;
    let mut owner = app.store.session(id).await.unwrap();
    owner.config.model = ash_core::ModelId::new("p/removed");
    app.store
        .update_session(owner.clone(), owner.revision)
        .await
        .unwrap();
    let branch = owner.selected_branch_id;
    app.followup(branch, ItemId::new(), "must finish first".into(), None)
        .await
        .unwrap();
    let (_, turn) = app
        .store
        .claim_dispatch(branch, None)
        .await
        .unwrap()
        .unwrap();
    app.store
        .finish_execution(
            turn.id,
            ash_core::TurnResult::Cancelled,
            ash_core::Usage::default(),
        )
        .await
        .unwrap();
    app.store.retire_execution(turn.id);
    let queued = ItemId::new();
    app.followup(branch, queued, "queued before compaction".into(), None)
        .await
        .unwrap();
    let before = app.store.session(id).await.unwrap();
    let before_branch = app.store.branch(branch).await.unwrap();
    assert!(before_branch.head.is_some());
    assert!(matches!(
        app.store
            .claim_compaction(id, before.revision, app.catalog.clone())
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    let after = app.store.session(id).await.unwrap();
    let after_branch = app.store.branch(branch).await.unwrap();
    assert_eq!(after.config.model, before.config.model);
    assert_eq!(after.revision, before.revision);
    assert_eq!(after_branch.provider_floor, before_branch.provider_floor);
    assert_eq!(after_branch.head, before_branch.head);
    assert_eq!(app.store.inbox(branch).await.unwrap()[0].id, queued);
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn drain_registers_with_a_full_mailbox_and_settles_only_its_root() {
    let Fixture {
        _directory,
        mut app,
        controls,
        exit,
    } = fixture().await;
    let (sender, commands) = mpsc::channel(1);
    app.sender = sender;
    let (fence, _) = oneshot::channel();
    assert!(app
        .sender
        .try_send(Queued {
            command: Command::TestFence { reply: fence },
            _bytes: None
        })
        .is_ok());
    let a = crate::tests::store_root(&app.store, _directory.path()).await;
    let b = crate::tests::store_root(&app.store, _directory.path()).await;
    // Keep A busy without an actual model task that could finish during the test.
    app.store.control.write().branches.insert(a);
    let busy = app.drain(a);
    let idle = app.drain(b);
    let missing = app.drain(SessionId::new());
    tokio::pin!(busy, idle, missing);
    assert!(futures::poll!(&mut busy).is_pending());
    assert!(futures::poll!(&mut idle).is_pending());
    assert!(futures::poll!(&mut missing).is_pending());

    let runtime = Runtime::new(
        app.store.clone(),
        app.resources.clone(),
        app.catalog.clone(),
    );
    let runtime = tokio::spawn(runtime.run(commands, controls));
    timeout(DEADLINE, &mut idle).await.unwrap().unwrap();
    assert!(matches!(
        timeout(DEADLINE, &mut missing).await.unwrap(),
        Err(AshError::App(AppError::NotFound))
    ));
    assert!(futures::poll!(&mut busy).is_pending());
    let (reply, _) = oneshot::channel();
    app.control
        .send(Queued {
            command: Command::Shutdown { reply },
            _bytes: None,
        })
        .await
        .unwrap();
    assert!(matches!(
        timeout(DEADLINE, busy).await.unwrap(),
        Err(AshError::App(AppError::StorageUnavailable))
    ));
    timeout(DEADLINE, runtime).await.unwrap().unwrap().unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn exact_stop_before_spawn_cancels_only_the_claimed_turn_without_runtime() {
    use ash_core::{TurnResult, Usage};
    let Fixture {
        _directory,
        mut app,
        controls: _,
        exit,
    } = fixture().await;
    app.bytes = Arc::new(Semaphore::new(1024));
    let session = crate::tests::store_root(&app.store, _directory.path()).await;
    let other = crate::tests::store_root(&app.store, _directory.path()).await;
    let branch = app.store.session(session).await.unwrap().selected_branch_id;
    for input in ["first", "second"] {
        app.followup(branch, ItemId::new(), input.into(), None)
            .await
            .unwrap();
    }
    let (_, first) = app
        .store
        .claim_dispatch(branch, None)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        app.cancel(other, first.id).await,
        Err(AshError::App(AppError::NotFound))
    ));
    timeout(DEADLINE, app.cancel(session, first.id))
        .await
        .unwrap()
        .unwrap();
    assert!(app.store.execution_cancellation(first.id).is_cancelled());
    app.store
        .finish_execution(first.id, TurnResult::Cancelled, Usage::default())
        .await
        .unwrap();
    app.store.retire_execution(first.id);
    let (_, second) = app
        .store
        .claim_dispatch(branch, None)
        .await
        .unwrap()
        .unwrap();
    app.cancel(session, first.id).await.unwrap();
    assert!(!app.store.execution_cancellation(second.id).is_cancelled());
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn bot_creation_commits_with_a_full_runtime_mailbox() {
    let Fixture {
        _directory,
        mut app,
        controls: _,
        exit,
    } = fixture().await;
    app.bytes = Arc::new(Semaphore::new(4096));
    install_fixture_model(&app);
    let (sender, mut commands) = mpsc::channel(1);
    app.sender = sender;
    let (reply, _) = oneshot::channel();
    assert!(app
        .sender
        .try_send(Queued {
            command: Command::TestFence { reply },
            _bytes: None
        })
        .is_ok());
    let request = crate::CreateBot {
        id: SessionId::new(),
        config: crate::BotConfiguration {
            name: "coordinator".into(),
            profile: crate::BotProfile::builtin().unwrap(),
            allowed_projects: vec![],
            model: None,
            enabled: true,
        },
    };
    let id = request.id;
    let created = timeout(DEADLINE, app.create_bot(request.clone()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(app.bot(id).await.unwrap().workspace, created.workspace);
    assert_eq!(
        app.store.input_changes.take_changed_sessions().get(&id),
        Some(&false)
    );

    let replay = timeout(DEADLINE, app.create_bot(request))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        replay.session.session.revision,
        created.session.session.revision
    );
    assert!(app.store.input_changes.take_changed_sessions().is_empty());
    assert!(matches!(
        commands.try_recv().unwrap().command,
        Command::TestFence { .. }
    ));
    assert!(commands.try_recv().is_err());
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn bot_ingress_and_configuration_commit_without_runtime_and_respect_target_barriers() {
    let Fixture {
        _directory,
        mut app,
        controls: _controls,
        exit,
    } = fixture().await;
    install_fixture_model(&app);
    app.bytes = Arc::new(Semaphore::new(4096));
    let (sender, mut commands) = mpsc::channel(1);
    app.sender = sender;
    let owner = SessionId::new();
    app.create_bot(crate::CreateBot {
        id: owner,
        config: crate::BotConfiguration {
            name: "Inbox".into(),
            profile: crate::BotProfile::builtin().unwrap(),
            allowed_projects: vec![],
            model: None,
            enabled: false,
        },
    })
    .await
    .unwrap();
    let account = crate::BotAutoAccount {
        bot_id: owner,
        transport: crate::ChannelTransport::Qq {
            app_id: "inbox".into(),
        },
    };
    let (reply, _) = oneshot::channel();
    assert!(app
        .sender
        .try_send(Queued {
            command: Command::TestFence { reply },
            _bytes: None
        })
        .is_ok());
    app.save_bot_auto_account(account.clone(), Some("test-secret".into()))
        .await
        .unwrap();
    let version = app
        .channel_credential_versions()
        .await
        .unwrap()
        .remove(&account.transport.account_id().unwrap());
    let submit = |sender: &str, id: &str| {
        app.receive_from_account(
            account.clone(),
            version.clone(),
            crate::ChannelInput {
                external_id: id.into(),
                conversation: format!("c2c:{sender}"),
                sender: sender.into(),
                reply_context: None,
                input: "queued without enabling".into(),
            },
            sender.into(),
        )
    };
    let first = timeout(DEADLINE, submit("alice", "first"))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(first.fresh);
    let alice = app.item(first.input_item_id).await.unwrap().session_id;
    let view = app.session(alice).await.unwrap();
    assert_eq!(view.queued, 1);
    assert!(!view.dispatch_enabled);
    assert_eq!(app.store.input_changes.take().get(&alice), Some(&true));
    let replay = timeout(DEADLINE, submit("alice", "first"))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(replay.input_item_id, first.input_item_id);
    assert!(!replay.fresh);
    assert!(app.store.input_changes.take().is_empty());

    app.store.control.write().branches.insert(alice);
    assert!(matches!(
        submit("alice", "second").await,
        Err(AshError::App(AppError::Busy))
    ));
    let unrelated = timeout(DEADLINE, submit("bob", "first"))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(unrelated.fresh);
    assert_eq!(app.session(alice).await.unwrap().queued, 1);
    // An enablement edit must roll back if any thread can't resume.
    let before = app.bot(owner).await.unwrap();
    let config = crate::BotConfiguration {
        name: "Enabled inbox".into(),
        enabled: true,
        ..before.configuration.clone()
    };
    let revision = before.session.session.revision;
    assert!(matches!(
        timeout(DEADLINE, app.update_bot(owner, config.clone(), revision))
            .await
            .unwrap(),
        Err(AshError::App(AppError::Busy))
    ));
    let current = app.bot(owner).await.unwrap();
    assert_eq!(current.session.session.revision, revision);
    assert_eq!(current.configuration, before.configuration);
    app.store.control.write().branches.remove(&alice);
    let enabled = timeout(DEADLINE, app.update_bot(owner, config, revision))
        .await
        .unwrap()
        .unwrap();
    assert!(enabled.configuration.enabled);
    assert!(app.session(alice).await.unwrap().dispatch_enabled);

    let (reply, _) = oneshot::channel();
    assert!(app
        .control
        .try_send(Queued {
            command: Command::TestFence { reply },
            _bytes: None
        })
        .is_ok());
    let disabled = timeout(DEADLINE, app.set_bot_enabled(owner, false))
        .await
        .unwrap()
        .unwrap();
    assert!(!disabled.configuration.enabled);
    assert!(disabled.session.stopping);
    assert!(!app.session(alice).await.unwrap().dispatch_enabled);
    assert!(matches!(
        submit("alice", "second").await,
        Err(AshError::App(AppError::Busy))
    ));
    assert!(matches!(
        app.save_bot_auto_account(account.clone(), Some("replacement".into()))
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    assert_eq!(
        app.channel_credential_versions()
            .await
            .unwrap()
            .get(&account.transport.account_id().unwrap()),
        version.as_ref()
    );
    assert!(matches!(
        commands.try_recv().unwrap().command,
        Command::TestFence { .. }
    ));
    assert!(commands.try_recv().is_err());
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn bot_store_reads_and_writes_do_not_require_a_polled_runtime() {
    let Fixture {
        _directory,
        mut app,
        controls: _,
        exit,
    } = fixture().await;
    app.bytes = Arc::new(Semaphore::new(4096));
    assert!(timeout(DEADLINE, app.bots())
        .await
        .unwrap()
        .unwrap()
        .is_empty());
    assert!(matches!(
        timeout(DEADLINE, app.bot(SessionId::new())).await.unwrap(),
        Err(AshError::App(AppError::NotFound))
    ));
    assert!(matches!(
        timeout(DEADLINE, app.bot_for_thread(SessionId::new()))
            .await
            .unwrap(),
        Err(AshError::App(AppError::NotFound))
    ));
    assert!(timeout(DEADLINE, app.channels())
        .await
        .unwrap()
        .unwrap()
        .is_empty());
    assert!(timeout(DEADLINE, app.bot_auto_accounts())
        .await
        .unwrap()
        .unwrap()
        .is_empty());
    assert!(timeout(DEADLINE, app.channel_credential_versions())
        .await
        .unwrap()
        .unwrap()
        .is_empty());
    assert!(timeout(DEADLINE, app.deliveries(None))
        .await
        .unwrap()
        .unwrap()
        .is_empty());
    assert!(timeout(DEADLINE, app.claim_delivery())
        .await
        .unwrap()
        .unwrap()
        .is_none());
    assert_eq!(app.account_cursor("account".into()).await.unwrap(), None);
    timeout(
        DEADLINE,
        app.set_account_cursor("account".into(), None, "first".into()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(
        app.set_account_cursor("account".into(), None, "conflict".into())
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert_eq!(
        app.account_cursor("account".into())
            .await
            .unwrap()
            .as_deref(),
        Some("first")
    );
    let (entered, started) = oneshot::channel();
    let (release, paused) = oneshot::channel();
    let store = app.store.clone();
    let worker = tokio::spawn(async move {
        store
            .call(move |_| {
                entered.send(()).unwrap();
                paused.blocking_recv().unwrap();
                Ok(())
            })
            .await
            .unwrap()
    });
    started.await.unwrap();
    {
        let request =
            app.set_account_cursor("account".into(), Some("first".into()), "second".into());
        tokio::pin!(request);
        assert!(futures::poll!(request.as_mut()).is_pending());
    }
    release.send(()).unwrap();
    worker.await.unwrap();
    timeout(DEADLINE, async {
        loop {
            if app
                .account_cursor("account".into())
                .await
                .unwrap()
                .as_deref()
                == Some("second")
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn model_defaults_and_preference_commits_do_not_wait_for_runtime() {
    let Fixture {
        _directory,
        mut app,
        controls: _,
        exit,
    } = fixture().await;
    let models = Models::from_config(serde_json::from_value(serde_json::json!({
        "providers": {"p": {"models": {"a": {"protocol": "openai"}, "b": {"protocol": "openai"}}}}
    })).unwrap()).unwrap();
    app.catalog = Arc::new(parking_lot::RwLock::new(Catalog {
        selected: "p/a".into(),
        models: Arc::new(models),
    }));
    app.bytes = Arc::new(Semaphore::new(4096));
    timeout(DEADLINE, app.set_default_model("p/b".into()))
        .await
        .unwrap()
        .unwrap();
    timeout(DEADLINE, app.set_child_default_model(Some("p/a".into())))
        .await
        .unwrap()
        .unwrap();
    let defaults = timeout(DEADLINE, app.model_defaults())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(defaults.model, "p/b");
    assert_eq!(defaults.child_model.as_deref(), Some("p/a"));
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn extension_save_invalidates_sources_even_when_the_caller_drops_its_reply() {
    use ash_core::{CancellationToken, Extension};
    let Fixture {
        _directory: dir,
        mut app,
        controls: _,
        exit,
    } = fixture().await;
    app.bytes = Arc::new(Semaphore::new(4096));
    let skill = dir.path().join(".agents/skills/review");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: review\ndescription: review fixture\n---\nReview carefully.",
    )
    .unwrap();
    let cancellation = CancellationToken::new();
    let preparation = ash_core::PrepareContext {
        session_id: SessionId::new(),
        turn_id: TurnId::new(),
        working_directory: dir.path(),
        cancellation: &cancellation,
        boundary: ash_core::PrepareBoundary::ModelRequest,
    };
    let before = app
        .resources
        .skills()
        .expect("fixture uses the default harness")
        .prepare(&preparation)
        .await
        .unwrap();
    assert!(before.sections.iter().any(|section| matches!(section,
            ash_core::ContextUpdate::SkillCatalog { entries } if entries.iter().any(|skill| skill.name == "review"))));
    let config = crate::ExtensionConfiguration {
        disabled_skills: ["review".to_owned()].into(),
        ..Default::default()
    };
    {
        let save = app.save_extension_configuration(config);
        tokio::pin!(save);
        assert!(futures::poll!(save.as_mut()).is_pending());
    }
    // The detached file replacement owns the guard until after invalidation.
    drop(
        timeout(DEADLINE, app.resources.extension_settings.lock())
            .await
            .unwrap(),
    );
    let after = app
        .resources
        .skills()
        .expect("fixture uses the default harness")
        .prepare(&preparation)
        .await
        .unwrap();
    assert!(after.sections.iter().all(|section| !matches!(section,
            ash_core::ContextUpdate::SkillCatalog { entries } if entries.iter().any(|skill| skill.name == "review"))));
    assert!(
        crate::settings::read_extensions(&dir.path().join("extensions.json"))
            .unwrap()
            .disabled_skills
            .contains("review")
    );
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn branch_change_waits_only_for_its_target_retirement() {
    use ash_core::{TurnResult, Usage};
    let Fixture {
        _directory,
        mut app,
        controls: _,
        exit,
    } = fixture().await;
    app.bytes = Arc::new(Semaphore::new(4096));
    let app = Arc::new(app);
    let a = crate::tests::store_root(&app.store, _directory.path()).await;
    let b = crate::tests::store_root(&app.store, _directory.path()).await;
    let branch = app.store.session(a).await.unwrap().selected_branch_id;
    app.followup(branch, ItemId::new(), "first".into(), None)
        .await
        .unwrap();
    let (_, turn) = app
        .store
        .claim_dispatch(branch, None)
        .await
        .unwrap()
        .unwrap();
    let revision = app.store.session(a).await.unwrap().revision;
    let retry = app.clone();
    let fork_a = BranchId::new();
    let mut change_a = tokio::spawn(async move { retry.fork(a, fork_a, None, revision).await });
    timeout(
        DEADLINE,
        app.store.execution_cancellation(turn.id).cancelled(),
    )
    .await
    .unwrap();
    assert!(app.store.control.read().branches.contains(&a));
    assert!(futures::poll!(&mut change_a).is_pending());

    // Force model resolution to need a durable change (p/m is not configured).
    // It must not touch the session or provider boundary before the target retires.
    let before = app.store.session(a).await.unwrap();
    let before_floor = app.store.branch(branch).await.unwrap().provider_floor;
    assert!(matches!(
        app.store
            .resolve_session_model(a, false, Some(before.revision), app.catalog.clone())
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    let after = app.store.session(a).await.unwrap();
    assert_eq!(after.config.model, before.config.model);
    assert_eq!(after.revision, before.revision);
    assert_eq!(
        app.store.branch(branch).await.unwrap().provider_floor,
        before_floor
    );

    let mut observer = app.observer().await.unwrap();
    app.subscribe(observer.id(), Scope::Session { session_id: b })
        .await
        .unwrap();
    let revision = app.store.session(b).await.unwrap().revision;
    let fork_b = BranchId::new();
    let changed = timeout(DEADLINE, app.fork(b, fork_b, None, revision))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(changed.session.session.selected_branch_id, fork_b);
    assert!(!changed.session.stopping);
    let mut notified = false;
    for _ in 0..2 {
        if let Some(crate::Observed::Change { change, .. }) =
            timeout(DEADLINE, observer.recv()).await.unwrap()
        {
            notified |= matches!(change.as_ref(), crate::Change::BranchesChanged { session_id } if *session_id == b);
        }
    }
    assert!(notified);

    app.store
        .finish_execution(turn.id, TurnResult::Cancelled, Usage::default())
        .await
        .unwrap();
    assert!(futures::poll!(&mut change_a).is_pending());
    app.store.retire_execution(turn.id);
    let changed = timeout(DEADLINE, change_a).await.unwrap().unwrap().unwrap();
    assert_eq!(changed.session.session.selected_branch_id, fork_a);
    app.store.close().await.unwrap();
    exit.send(Ok(())).unwrap();
}

#[tokio::test]
async fn tree_stop_commits_before_runtime_and_blocks_only_its_scope() {
    use crate::storage::DispatchState;
    let Fixture {
        _directory,
        app,
        controls: _,
        exit,
    } = fixture().await;
    let a = crate::tests::store_root(&app.store, _directory.path()).await;
    let b = crate::tests::store_root(&app.store, _directory.path()).await;
    let stop = app.stop(a);
    tokio::pin!(stop);
    assert!(futures::poll!(stop.as_mut()).is_pending());
    // The Store query is ordered after the admitted pause; no Runtime is polled.
    assert_eq!(
        app.store.dispatch_state(a).await.unwrap(),
        DispatchState::Paused
    );
    assert!(matches!(
        app.resume(a).await,
        Err(AshError::App(AppError::Busy))
    ));
    timeout(DEADLINE, app.resume(b)).await.unwrap().unwrap();
    assert!(futures::poll!(stop.as_mut()).is_pending());
    app.store.close().await.unwrap();
    assert!(matches!(
        timeout(DEADLINE, stop).await.unwrap(),
        Err(AshError::App(AppError::StorageUnavailable))
    ));
    exit.send(Ok(())).unwrap();
}
