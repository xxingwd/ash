use super::*;
use crate::observation::Watcher;
use ash_core::{Input, ItemSummary, ToolCallId, ToolProgress, TurnCursor};

impl Runtime {
    async fn send_user_input(
        &mut self,
        branch_id: BranchId,
        item_id: ItemId,
        input: Input,
        in_reply_to: Option<ItemId>,
        mode: ash_core::InputMode,
    ) -> Result<()> {
        self.store
            .submit_user_input(
                branch_id,
                item_id,
                crate::storage::ValidatedInput::new(input)?,
                in_reply_to,
                mode,
                None,
            )
            .await?;
        for (id, history_changed) in self.store.input_changes.take() {
            self.publish_committed_input(id, history_changed).await?;
        }
        Ok(())
    }
}

#[tokio::test]
async fn committed_input_is_acknowledged_even_when_session_publication_fails() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let session = context.session_id;
    let branch = runtime.active[&session].turn.branch_id;
    let (watcher, mut events, _) = Watcher::new();
    runtime.store.observers.lock().watchers.insert(1, watcher);
    runtime
        .store
        .subscribe(
            1,
            Scope::Session {
                session_id: session,
            },
        )
        .await
        .unwrap();

    // Inject skips workspace admission. The subsequent projection still needs it.
    runtime
        .store
        .call(move |db| {
            db.execute(
                "DELETE FROM session_workspaces WHERE session_id=?1",
                [session.to_string()],
            )
            .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    runtime.publish_session(session).await.unwrap();
    assert!(
        matches!(events.try_recv(), Ok(Observed::Change { change, .. }) if matches!(change.as_ref(), Change::SessionChanged { session_id } if *session_id == session))
    );

    let id = ItemId::new();
    for _ in 0..2 {
        runtime
            .send_user_input(
                branch,
                id,
                "injected context".into(),
                None,
                ash_core::InputMode::Inject,
            )
            .await
            .unwrap();
    }
    let saved = runtime.store.item(id).await.unwrap();
    assert_eq!(saved.session_id, session);
    assert!(
        matches!(events.try_recv(), Ok(Observed::Change { change, .. })
        if matches!(change.as_ref(), Change::QueueChanged { session_id } if *session_id == session))
    );
    let changes = std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>();
    assert_eq!(changes.iter().filter(|event| matches!(event, Observed::Change { change, .. } if matches!(change.as_ref(), Change::QueueChanged { .. }))).count(), 0, "replay must not publish a second queue change");
}

#[tokio::test]
async fn failed_copy_publication_disconnects_watchers_without_changing_commit() {
    let (dir, mut runtime, _, _) = inbox_fixture().await;
    let source_id = crate::tests::store_root(&runtime.store, dir.path()).await;
    let source = runtime.store.session(source_id).await.unwrap();
    let destination = SessionId::new();
    let (watcher, mut events, closed) = Watcher::new();
    runtime.store.observers.lock().watchers.insert(1, watcher);
    runtime
        .store
        .subscribe(
            1,
            Scope::Project {
                project_id: source.project_id,
            },
        )
        .await
        .unwrap();

    // The copy transaction needs the source binding. Publication needs the new binding.
    runtime
        .store
        .call(move |db| {
            db.execute_batch(&format!(
                "CREATE TRIGGER fail_copy_projection AFTER INSERT ON session_workspaces
                WHEN NEW.session_id='{destination}' BEGIN
                DELETE FROM session_workspaces WHERE session_id=NEW.session_id;
                END;"
            ))
            .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    assert!(runtime
        .store
        .copy_session(source.id, destination)
        .await
        .unwrap()
        .is_some());
    runtime.publish_committed_metadata().await.unwrap();
    assert!(runtime
        .store
        .copy_session(source.id, destination)
        .await
        .unwrap()
        .is_none());
    let saved = runtime.store.session(destination).await.unwrap();
    assert_eq!(saved.origin.unwrap().session_id, source.id);
    assert_eq!(*closed.borrow(), None);
    assert!(
        matches!(events.try_recv(), Ok(Observed::Change { change, .. }) if matches!(change.as_ref(), Change::SessionChanged { session_id } if *session_id == destination))
    );
}

#[tokio::test]
async fn shutdown_rejects_undispatched_commands_before_confirming_store_close() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let (commands, inbox) = mpsc::channel(1);
    let (controls, control_inbox) = mpsc::channel(1);
    let bytes = Arc::new(Semaphore::new(2));
    let resources = Arc::new(Resources::new(
        Arc::new(AppConfig {
            data_dir: dir.path().into(),
            ..Default::default()
        }),
        commands.downgrade(),
        Arc::clone(&bytes),
        crate::Harness::default(),
    ));
    let models = Models::from_config(
        serde_json::from_value(serde_json::json!({
            "providers": { "fixture": { "models": { "m": { "protocol": "openai", "context_window": 200000 } } } }
        }))
        .unwrap(),
    )
    .unwrap();
    let mut runtime = Runtime::new(
        store.clone(),
        resources,
        Arc::new(parking_lot::RwLock::new(Catalog {
            selected: "fixture/m".into(),
            models: Arc::new(models),
        })),
    );

    // Block the SQLite worker so the accepted Shutdown cannot be acknowledged yet.
    let (entered, blocked) = oneshot::channel();
    let (unblock, release) = oneshot::channel();
    let worker = tokio::spawn(async move {
        store
            .call(move |_| {
                entered.send(()).unwrap();
                let _ = release.blocking_recv();
                Ok(())
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), blocked)
        .await
        .unwrap()
        .unwrap();
    let (reply, mut shutdown) = oneshot::channel();
    runtime.handle(Command::Shutdown { reply }).await.unwrap();
    let mut command = Box::pin(crate::app::request(&commands, &bytes, 1, |reply| {
        Command::TestFence { reply }
    }));
    let mut control = Box::pin(crate::app::request(&controls, &bytes, 1, |reply| {
        Command::TestFence { reply }
    }));
    assert!(futures::poll!(command.as_mut()).is_pending());
    assert!(futures::poll!(control.as_mut()).is_pending());
    assert_eq!(bytes.available_permits(), 0);

    let task = tokio::spawn(runtime.run(inbox, control_inbox));
    let (command, control) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(command, control)
    })
    .await
    .unwrap();
    assert!(matches!(
        command,
        Err(AshError::App(AppError::StorageUnavailable))
    ));
    assert!(matches!(
        control,
        Err(AshError::App(AppError::StorageUnavailable))
    ));
    assert_eq!(bytes.available_permits(), 2);
    assert!(matches!(
        shutdown.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));

    unblock.send(()).unwrap();
    worker.await.unwrap().unwrap();
    shutdown.await.unwrap().unwrap();
    task.await.unwrap().unwrap();
    Store::open(dir.path())
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
}

#[tokio::test]
async fn dispatch_wake_does_not_authorize_a_paused_queue() {
    let (dir, mut runtime, _, _) = inbox_fixture().await;
    let id = crate::tests::store_root(&runtime.store, dir.path()).await;
    let branch = runtime.store.session(id).await.unwrap().selected_branch_id;
    runtime
        .store
        .send_mode(
            branch,
            ItemId::new(),
            "paused input".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    runtime
        .store
        .set_dispatch_state(id, storage::DispatchState::Paused)
        .await
        .unwrap();
    runtime.wake_dispatch(id);
    runtime.scan_dispatch = false;
    runtime.dispatch().await.unwrap();
    assert!(!runtime.active.contains_key(&id));
    assert!(!runtime
        .store
        .dispatch_candidates()
        .await
        .unwrap()
        .contains(&id));
    assert_eq!(
        runtime.store.dispatch_state(id).await.unwrap(),
        storage::DispatchState::Paused
    );
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn process_baseline_and_later_operations_share_the_runtime_order() {
    use ash_agent::engine::PartChange;
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let (watcher, mut receiver, _) = Watcher::new();
    runtime.store.observers.lock().watchers.insert(1, watcher);
    runtime
        .store
        .subscribe(
            1,
            Scope::Session {
                session_id: context.session_id,
            },
        )
        .await
        .unwrap();
    let turn_id = context.turn_id;
    let mut text = Part::text("first");
    let call_id = ToolCallId::new();
    let mut tool = Part::new(ash_core::ItemBody::Tool {
        preview: Default::default(),
        call_id: call_id.clone(),
        name: "bash".into(),
        progress: ToolProgress::Running {
            input: serde_json::json!({"command":"true"}),
        },
    });
    let answer = Part::text("answer");
    runtime
        .engine_event(EngineEvent::Change {
            turn_id,
            changes: vec![
                PartChange::Put(Box::new(text.clone())),
                PartChange::Put(Box::new(tool.clone())),
                PartChange::Put(Box::new(answer.clone())),
            ],
            usage: Usage::default(),
        })
        .await
        .unwrap();
    runtime.flush_messages();
    while receiver.try_recv().is_ok() {}
    // The direct timeline read includes changes accepted before sampling.
    runtime
        .engine_event(EngineEvent::Change {
            turn_id,
            changes: vec![PartChange::Append {
                part_id: text.id,
                text: " before baseline".into(),
            }],
            usage: Usage::default(),
        })
        .await
        .unwrap();
    tool.body = PartBody::Output(ash_core::ItemBody::Tool {
        preview: Default::default(),
        call_id,
        name: "bash".into(),
        progress: ToolProgress::Finished {
            input: serde_json::json!({"command":"true"}),
            result: Ok(ToolOutput::from("done")),
        },
    });
    runtime
        .engine_event(EngineEvent::Tool {
            turn_id,
            part: Box::new(tool.clone()),
        })
        .await
        .unwrap();
    let branch = runtime.active[&context.session_id].turn.branch_id;
    let page = runtime
        .store
        .timeline_page(
            context.session_id,
            context.session_id,
            branch,
            turn_id,
            crate::ItemPosition::Latest,
        )
        .await
        .unwrap();
    let text_id = ash_core::ItemId::from(uuid::Uuid::from(text.id));
    let tool_id = ash_core::ItemId::from(uuid::Uuid::from(tool.id));
    assert!(matches!(
        &page.rows.iter().find_map(|row| match row { crate::TimelineRow::Item { item } if item.id == text_id => Some(&item.body), _ => None }).unwrap(),
        crate::ItemPreview::Message { content, .. }
            if matches!(content.as_slice(), [crate::MessageContentView::Text { text, .. }] if text == "first before baseline")
    ));
    assert!(page.rows.iter().any(
        |row| matches!(row, crate::TimelineRow::Group { start, .. } if start.item_id == tool_id)
    ));
    while receiver.try_recv().is_ok() {}
    runtime
        .engine_event(EngineEvent::Change {
            turn_id,
            changes: vec![PartChange::Append {
                part_id: text.id,
                text: " after baseline".into(),
            }],
            usage: Usage::default(),
        })
        .await
        .unwrap();
    runtime.flush_messages();
    if let Some(ash_core::ItemBody::Message { content, .. }) = text.body.output_mut() {
        let [ash_core::MessageContent::Text { text }] = content.as_mut_slice() else {
            panic!("expected text")
        };
        *text = "first before baseline after baseline".into();
    }
    let parts: Arc<[Part]> = vec![text.clone(), tool.clone(), answer.clone()].into();
    runtime
        .engine_event(EngineEvent::Stage {
            turn_id,
            parts: parts.clone(),
        })
        .await
        .unwrap();
    let (reply, committed) = oneshot::channel();
    runtime
        .commit(CommitRequest {
            turn_id,
            part_ids: parts.iter().map(|part| part.id).collect(),
            usage: Usage::default(),
            reply,
        })
        .await
        .unwrap();
    committed.await.unwrap().unwrap();
    let revoked = Part::text("must not survive cancellation");
    runtime
        .engine_event(EngineEvent::Change {
            turn_id,
            changes: vec![PartChange::Put(Box::new(revoked.clone()))],
            usage: Usage::default(),
        })
        .await
        .unwrap();
    runtime.flush_messages();
    let task_id = runtime.active[&context.session_id].task_id;
    runtime
        .completed(Ok((
            task_id,
            engine::ExecutionOutcome {
                turn_id,
                result: TurnResult::Cancelled,
                usage: Usage::default(),
            },
        )))
        .await
        .unwrap();
    let text_id = ash_core::ItemId::from(uuid::Uuid::from(text.id));
    let revoked_id = ash_core::ItemId::from(uuid::Uuid::from(revoked.id));
    #[derive(Debug, PartialEq, Eq)]
    enum ProcessEvent {
        Append,
        Confirmed,
        Removed,
        TerminalInvalidation,
        Finished,
    }
    let mut events = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        if let Observed::Change { change, .. } = event {
            match change.as_ref() {
                Change::ItemsChanged { item_ids, .. } if item_ids.contains(&text_id) => {
                    if !events.contains(&ProcessEvent::Append) {
                        events.push(ProcessEvent::Append);
                    } else {
                        events.push(ProcessEvent::Confirmed);
                    }
                }
                Change::ItemsRemoved { item_ids, .. } if item_ids.contains(&revoked_id) => {
                    events.push(ProcessEvent::Removed)
                }
                Change::TimelineChanged { .. } if events.last() == Some(&ProcessEvent::Removed) => {
                    events.push(ProcessEvent::TerminalInvalidation)
                }
                Change::TurnChanged { .. }
                    if events.last() == Some(&ProcessEvent::TerminalInvalidation) =>
                {
                    events.push(ProcessEvent::Finished)
                }
                _ => {}
            }
        }
    }
    let confirmed = runtime
        .store
        .item_overviews(
            context.session_id,
            context.session_id,
            branch,
            turn_id,
            vec![text_id],
        )
        .await
        .unwrap();
    assert_eq!(confirmed[0].durability, crate::ItemDurability::Confirmed);
    assert!(
        matches!(&confirmed[0].body, crate::ItemPreview::Message { content, .. } if matches!(content.as_slice(), [crate::MessageContentView::Text { text, .. }] if text == "first before baseline after baseline"))
    );
    assert!(matches!(
        runtime.store.turn(turn_id).await.unwrap().state,
        ash_core::TurnState::Finished {
            result: TurnResult::Cancelled,
            ..
        }
    ));
    assert_eq!(
        events,
        [
            ProcessEvent::Append,
            ProcessEvent::Confirmed,
            ProcessEvent::Removed,
            ProcessEvent::TerminalInvalidation,
            ProcessEvent::Finished
        ]
    );
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn resume_authorizes_one_injected_execution_and_preserves_future_followups() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let active = runtime.active.remove(&context.session_id).unwrap();
    active.cancellation.cancel();
    runtime
        .store
        .finish_execution(
            active.turn.id,
            ash_core::TurnResult::Stopped(ash_core::StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
    let branch = active.session.selected_branch_id;
    let (first, _) = runtime
        .store
        .send_mode(
            branch,
            ash_core::ItemId::new(),
            "report to resume".into(),
            None,
            None,
            ash_core::InputMode::Inject,
        )
        .await
        .unwrap();
    runtime
        .store
        .resume_dispatch_scope(context.session_id)
        .await
        .unwrap();
    for (id, _) in runtime.store.input_changes.take() {
        runtime.wake_dispatch(id);
    }
    assert_eq!(
        runtime
            .store
            .dispatch_state(context.session_id)
            .await
            .unwrap(),
        storage::DispatchState::Resume
    );
    runtime.dispatch().await.unwrap();
    while !runtime.active.contains_key(&context.session_id) {
        let (id, claim) = runtime.claims.join_next().await.unwrap().unwrap();
        runtime.finish_claim(id, claim).await.unwrap();
    }
    let execution = runtime.active[&context.session_id].turn.id;
    assert!(matches!(
        runtime.store.turn(execution).await.unwrap().state,
        ash_core::TurnState::Running { .. }
    ));
    assert_eq!(
        runtime.store.item(first.id).await.unwrap().turn_id,
        execution
    );
    runtime.close_inbox(execution).unwrap();
    let (later, _) = runtime
        .store
        .send_mode(
            branch,
            ash_core::ItemId::new(),
            "report during final response".into(),
            None,
            None,
            ash_core::InputMode::Inject,
        )
        .await
        .unwrap();
    runtime
        .store
        .finish_execution(
            execution,
            ash_core::TurnResult::Stopped(ash_core::StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
    assert!(runtime
        .store
        .claim_dispatch(branch, None)
        .await
        .unwrap()
        .is_none());
    assert!(
        matches!(runtime.store.turn(later.turn_id).await.unwrap().state, ash_core::TurnState::Pending { first_item } if first_item == later.id)
    );
    let (task, _) = runtime
        .store
        .send_mode(
            branch,
            ash_core::ItemId::new(),
            "next active task".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (claimed, _) = runtime
        .store
        .claim_dispatch(branch, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, task.id);
    assert!(
        matches!(runtime.store.turn(later.turn_id).await.unwrap().state, ash_core::TurnState::Pending { first_item } if first_item == later.id)
    );
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

pub(super) async fn inbox_fixture() -> (tempfile::TempDir, Runtime, ToolContext, Session) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let root = crate::tests::store_root(&store, dir.path()).await;
    let session = store.session(root).await.unwrap();
    let mut child = session.clone();
    child.id = SessionId::new();
    child.parent_id = Some(root);
    child.selected_branch_id = BranchId::new();
    store.create_session(child.clone()).await.unwrap();
    store
        .send_mode(
            session.selected_branch_id,
            ash_core::ItemId::new(),
            "start".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, execution) = store
        .claim_authorized(session.selected_branch_id, storage::StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    let (execution, confirmed) = store
        .confirm(
            execution.id,
            storage::transactions::Confirmation {
                expected_next_position: 1,
                items: Vec::new(),
                consume: Vec::new(),
                accept_initial: true,
                usage: Usage::default(),
            },
            Default::default(),
        )
        .await
        .unwrap();
    store
        .send_mode(
            child.selected_branch_id,
            ash_core::ItemId::new(),
            "child work".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (sender, _) = mpsc::channel(1);
    let resources = Arc::new(Resources::new(
        Arc::new(AppConfig {
            data_dir: dir.path().into(),
            ..Default::default()
        }),
        sender.downgrade(),
        Arc::new(Semaphore::new(1024)),
        crate::Harness::default(),
    ));
    let models = Arc::new(Models::from_config(serde_json::from_value(serde_json::json!({"providers":{"p":{"api_key":"fixture","models":{"m":{"protocol":"openai","context_window":200000}}}}})).unwrap()).unwrap());
    let mut runtime = Runtime::new(
        store,
        resources,
        Arc::new(parking_lot::RwLock::new(Catalog {
            selected: "p/m".into(),
            models,
        })),
    );
    let task = runtime.tasks.spawn(std::future::pending());
    let cancellation = runtime.store.execution_cancellation(execution.id);
    let context = ToolContext {
        session_id: root,
        turn_id: execution.id,
        part_id: PartId::new(),
        cancellation: cancellation.clone(),
        deadline: None,
    };
    let mut temporary_parts = crate::active_parts::ActiveParts::default();
    temporary_parts.start_position = confirmed.last().map_or(0, |item| item.position + 1);
    let temporary_parts = Arc::new(parking_lot::Mutex::new(temporary_parts));
    runtime
        .store
        .active_parts
        .write()
        .insert(root, (execution.id, temporary_parts.clone()));
    runtime.active.insert(
        root,
        ActiveExecution {
            turn: execution,
            confirmed,
            temporary_parts,
            published_usage: Usage::default(),

            confirmed_output: false,
            published_output: false,
            update_pending: false,
            session,
            cancellation,
            task_id: task.id(),
            compact_reply: None,
            reservations: Default::default(),
            promoted: Default::default(),
            receipt_ids: Default::default(),
            receiving: Receiving::Open,
            staged: None,
        },
    );
    runtime
        .store
        .set_dispatch_state(root, storage::DispatchState::Queued)
        .await
        .unwrap();
    runtime
        .store
        .set_dispatch_state(child.id, storage::DispatchState::Queued)
        .await
        .unwrap();
    (dir, runtime, context, child)
}
async fn assert_pending(store: &Store, id: ash_core::ItemId) {
    let item = store.item(id).await.unwrap();
    assert!(matches!(store.turn(item.turn_id).await.unwrap().state,
        ash_core::TurnState::Pending { first_item } if first_item == id));
}

// cargo test -p ash-app --release --lib metadata_scope_latency -- --ignored --nocapture
#[tokio::test]
#[ignore = "synthetic performance fixture"]
async fn metadata_scope_latency() {
    let (dir, runtime, context, child) = inbox_fixture().await;
    let root = context.session_id;
    let unrelated_project = runtime
        .store
        .register_project(dir.path().join("unrelated"), None, None)
        .await
        .unwrap();
    for index in 0..110 {
        let mut session = child.clone();
        session.id = SessionId::new();
        session.selected_branch_id = BranchId::new();
        if index >= 62 {
            session.parent_id = None;
            session.root_id = session.id;
        }
        if index >= 78 {
            session.project_id = unrelated_project.id;
        }
        runtime.store.create_session(session).await.unwrap();
    }
    let scopes = [
        (
            Scope::Project {
                project_id: child.project_id,
            },
            17,
        ),
        (Scope::Session { session_id: root }, 64),
    ];
    for (scope, members) in scopes {
        let read = || async {
            match scope {
                Scope::Project { project_id } => runtime.store.project_sessions(project_id).await,
                Scope::Session { session_id } => {
                    runtime.store.session_collaboration(session_id).await
                }
                Scope::Projects => unreachable!(),
            }
            .unwrap()
        };
        for _ in 0..8 {
            assert_eq!(read().await.len(), members);
        }
        let mut timings = Vec::new();
        for _ in 0..80 {
            let start = std::time::Instant::now();
            let rows = read().await;
            timings.push(start.elapsed());
            std::hint::black_box(rows);
        }
        timings.sort_unstable();
        eprintln!(
            "{members} members: median {:?}, p95 {:?}",
            timings[40], timings[75]
        );
    }
    runtime.store.close().await.unwrap();
}

thread_local! {
    static SESSION_ROW_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[tokio::test]
async fn session_lists_reuse_the_session_rows_already_read() {
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    let (_dir, mut runtime, context, child) = inbox_fixture().await;
    runtime
        .store
        .call(|c| {
            SESSION_ROW_READS.set(0);
            c.trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(|event| {
                    if let TraceEvent::Stmt(statement, _) = event {
                        if statement.sql() == "SELECT * FROM sessions WHERE id=?1" {
                            SESSION_ROW_READS.set(SESSION_ROW_READS.get() + 1);
                        }
                    }
                }),
            );
            Ok(())
        })
        .await
        .unwrap();
    let views = runtime
        .store
        .session_headers(None, Some(context.session_id))
        .await
        .unwrap();
    let rereads = runtime
        .store
        .call(|c| {
            c.trace_v2(TraceEventCodes::empty(), None);
            Ok(SESSION_ROW_READS.get())
        })
        .await
        .unwrap();
    assert_eq!(views.len(), 2);
    assert!(views
        .iter()
        .any(|view| view.session.id == context.session_id
            && view.active_turn_id == Some(context.turn_id)));
    assert!(views.iter().any(|view| view.session.id == child.id
        && view.session.parent_id == Some(context.session_id)
        && view.active_turn_id.is_none()
        && view.queued == 1));
    assert_eq!(
        rereads, 0,
        "listing should not reload each full Session row"
    );
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn project_and_collaboration_reads_keep_distinct_membership() {
    let (_dir, mut runtime, context, child) = inbox_fixture().await;
    let root = context.session_id;
    let live_usage = Usage {
        input_tokens: 11,
        output_tokens: 7,
        generation_ms: 3,
    };
    runtime
        .active
        .get_mut(&root)
        .unwrap()
        .temporary_parts
        .lock()
        .usage = live_usage;
    let independent_id = SessionId::new();
    let independent = Session {
        id: independent_id,
        root_id: independent_id,
        parent_id: None,
        selected_branch_id: BranchId::new(),
        ..child.clone()
    };
    runtime
        .store
        .create_session(independent.clone())
        .await
        .unwrap();
    let project = runtime
        .store
        .project_sessions(child.project_id)
        .await
        .unwrap();
    let session = runtime.store.session_collaboration(child.id).await.unwrap();
    let mut project_ids = [root, independent.id];
    project_ids.sort_unstable();
    assert_eq!(
        project
            .iter()
            .map(|view| view.session.id)
            .collect::<Vec<_>>(),
        project_ids
    );
    let mut tree_ids = [root, child.id];
    tree_ids.sort_unstable();
    assert_eq!(
        session
            .iter()
            .map(|view| view.session.id)
            .collect::<Vec<_>>(),
        tree_ids
    );
    for view in session {
        let single = runtime.store.session_header(view.session.id).await.unwrap();
        let expected = serde_json::to_value(single).unwrap();
        assert_eq!(serde_json::to_value(&view).unwrap(), expected);
        if view.session.id == root {
            let root_row = project
                .iter()
                .find(|member| member.session.id == root)
                .unwrap();
            assert_eq!(serde_json::to_value(root_row).unwrap(), expected);
            assert_eq!(view.child_count, 1);
            assert_eq!(view.usage, live_usage);
            assert!(view.active_started_at.is_some());
        } else {
            assert_eq!(view.queued, 1);
            assert!(view.active_turn_id.is_none());
        }
    }
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn host_waits_reclaim_closed_receivers_before_checking_capacity() {
    let (_dir, mut runtime, context, child) = inbox_fixture().await;
    let source = ash_core::ItemRef {
        session_id: context.session_id,
        item_id: runtime.active[&context.session_id].confirmed[0].id,
        content_index: None,
    };
    let request = crate::WaitAgents {
        agent_ids: Some(vec![child.id]),
        timeout: Some(300),
    };
    let mut receivers = Vec::new();
    for _ in 0..128 {
        let (reply, receiver) = oneshot::channel();
        runtime
            .wait_host(
                uuid::Uuid::new_v4(),
                source.clone(),
                request.clone(),
                CancellationToken::new(),
                reply,
            )
            .await;
        receivers.push(receiver);
    }
    assert_eq!(runtime.host_waits.len(), 128);
    drop(receivers);
    // A dropped future closes its reply before settlement.
    let (reply, mut receiver) = oneshot::channel();
    runtime
        .wait_host(
            uuid::Uuid::new_v4(),
            source,
            request,
            CancellationToken::new(),
            reply,
        )
        .await;
    assert!(
        matches!(
            receiver.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ),
        "a live wait must be registered instead of receiving Overloaded for abandoned waits"
    );
    assert_eq!(runtime.host_waits.len(), 1);
    drop(receiver);
    runtime.settle_agent_waits().await;
    assert!(runtime.host_waits.is_empty());
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn host_waits_are_bounded_release_on_cancel_and_never_discount_execution_capacity() {
    let (_dir, mut runtime, context, child) = inbox_fixture().await;
    let source = ash_core::ItemRef {
        session_id: context.session_id,
        item_id: runtime.active[&context.session_id].confirmed[0].id,
        content_index: None,
    };
    for _ in 1..32 {
        let mut session = child.clone();
        session.id = SessionId::new();
        session.selected_branch_id = BranchId::new();
        runtime.store.create_session(session.clone()).await.unwrap();
        runtime
            .store
            .send_mode(
                session.selected_branch_id,
                ash_core::ItemId::new(),
                "held".into(),
                None,
                None,
                ash_core::InputMode::Followup,
            )
            .await
            .unwrap();
        let (first, turn) = runtime
            .store
            .claim_authorized(session.selected_branch_id, storage::StartPermission::Queued)
            .await
            .unwrap()
            .unwrap();
        let task = runtime.tasks.spawn(std::future::pending());
        runtime.active.insert(
            session.id,
            ActiveExecution {
                turn,
                confirmed: vec![first.as_ref().clone()],
                session,
                task_id: task.id(),
                cancellation: CancellationToken::new(),
                temporary_parts: Default::default(),
                published_usage: Usage::default(),

                confirmed_output: false,
                published_output: false,
                update_pending: false,
                compact_reply: None,
                reservations: Default::default(),
                promoted: Default::default(),
                receipt_ids: Default::default(),
                receiving: Receiving::Open,
                staged: None,
            },
        );
    }
    assert!(runtime.at_capacity());
    let permits = (
        runtime.limits.models.available_permits(),
        runtime.limits.tools.available_permits(),
    );
    let cancellation = CancellationToken::new();
    let mut receivers = Vec::new();
    for _ in 0..128 {
        let (reply, receiver) = oneshot::channel();
        runtime
            .wait_host(
                uuid::Uuid::new_v4(),
                source.clone(),
                crate::WaitAgents {
                    agent_ids: Some(vec![child.id]),
                    timeout: Some(300),
                },
                cancellation.clone(),
                reply,
            )
            .await;
        receivers.push(receiver);
    }
    assert_eq!(runtime.host_waits.len(), 128);
    assert!(runtime.agent_waits.is_empty());
    assert!(runtime.at_capacity());
    assert_eq!(
        (
            runtime.limits.models.available_permits(),
            runtime.limits.tools.available_permits()
        ),
        permits
    );
    let (reply, receiver) = oneshot::channel();
    runtime
        .wait_host(
            uuid::Uuid::new_v4(),
            source,
            crate::WaitAgents {
                agent_ids: Some(vec![child.id]),
                timeout: None,
            },
            CancellationToken::new(),
            reply,
        )
        .await;
    assert!(matches!(
        receiver.await.unwrap(),
        Err(AshError::App(AppError::Overloaded))
    ));
    cancellation.cancel();
    runtime.settle_agent_waits().await;
    assert!(runtime.host_waits.is_empty());
    for receiver in receivers {
        assert!(matches!(receiver.await.unwrap(), Err(AshError::Cancelled)));
    }
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

async fn register_wait(
    runtime: &mut Runtime,
    context: ToolContext,
    target: SessionId,
) -> oneshot::Receiver<Result<ToolOutput>> {
    let (reply, receiver) = oneshot::channel();
    runtime
        .wait_agent(
            context,
            crate::waiting::WaitAgents {
                agent_ids: Some(vec![target]),
                timeout: Some(1),
            },
            reply,
        )
        .await;
    receiver
}
fn wait_reason(output: ToolOutput) -> String {
    let value: serde_json::Value = serde_json::from_str(&output.text).unwrap();
    assert!(!value.as_object().unwrap().contains_key("messages"));
    value["reason"].as_str().unwrap().to_owned()
}
#[tokio::test]
async fn receipts_and_context_do_not_hide_the_latest_displayable_step() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let text = Part::text("latest answer");
    runtime
        .engine_event(EngineEvent::Stage {
            turn_id: context.turn_id,
            parts: vec![text.clone()].into(),
        })
        .await
        .unwrap();
    let (reply, committed) = oneshot::channel();
    runtime
        .commit(CommitRequest {
            turn_id: context.turn_id,
            part_ids: vec![text.id],
            usage: Usage::default(),
            reply,
        })
        .await
        .unwrap();
    committed.await.unwrap().unwrap();
    let active = runtime.active.get_mut(&context.session_id).unwrap();
    let receipt = Part {
        id: ash_core::PartId::new(),
        body: PartBody::Received {
            input_ids: vec![ash_core::ItemId::new()],
        },
        provider: None,
    };
    let text_id = ash_core::ItemId::from(uuid::Uuid::from(text.id));
    assert_eq!(active.current_step().unwrap().id, text_id);
    active.temporary_parts.lock().put(receipt, true).unwrap();
    active
        .temporary_parts
        .lock()
        .put(
            Part::new(ash_core::ItemBody::ContextBaseline {
                values: vec![],
                system: String::new(),
            }),
            true,
        )
        .unwrap();
    assert_eq!(active.current_step().unwrap().id, text_id);
    let later = Part::text("later temporary output");
    active
        .temporary_parts
        .lock()
        .put(later.clone(), true)
        .unwrap();
    assert_eq!(
        active.current_step().unwrap().id,
        ash_core::ItemId::from(uuid::Uuid::from(later.id))
    );
    active.temporary_parts.lock().clear(true);
    assert_eq!(active.current_step().unwrap().id, text_id);
}
#[tokio::test(start_paused = true)]
async fn followup_waits_while_steer_and_inject_are_received_in_queue_order() {
    let (_dir, mut runtime, context, child) = inbox_fixture().await;
    let branch = runtime.active[&context.session_id].turn.branch_id;
    let mut waiting = register_wait(&mut runtime, context.clone(), child.id).await;
    let followup = ash_core::ItemId::new();
    runtime
        .send_user_input(
            branch,
            followup,
            "next task".into(),
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    runtime.settle_agent_waits().await;
    let result = waiting.try_recv();
    assert!(
        matches!(result, Err(oneshot::error::TryRecvError::Empty)),
        "followup unexpectedly released the wait: {result:?}"
    );
    assert!(runtime
        .receive_inputs(context.turn_id)
        .await
        .unwrap()
        .is_none());

    let steer = ash_core::ItemId::new();
    let inject = ash_core::ItemId::new();
    for (id, mode) in [
        (steer, ash_core::InputMode::Steer),
        (inject, ash_core::InputMode::Inject),
    ] {
        runtime
            .send_user_input(branch, id, "current context".into(), None, mode)
            .await
            .unwrap();
    }
    runtime.settle_agent_waits().await;
    assert_eq!(
        wait_reason(waiting.await.unwrap().unwrap()),
        "input_available"
    );
    let batch = runtime
        .receive_inputs(context.turn_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        batch
            .inputs
            .iter()
            .map(|input| ash_core::ItemId::from(uuid::Uuid::from(input.id)))
            .collect::<Vec<_>>(),
        [steer, inject]
    );
    let pending = runtime.store.item(followup).await.unwrap();
    assert!(
        matches!(runtime.store.turn(pending.turn_id).await.unwrap().state, ash_core::TurnState::Pending { first_item } if first_item == followup)
    );
    let receipt = batch.part();
    let active = runtime.active.get_mut(&context.session_id).unwrap();
    active
        .temporary_parts
        .lock()
        .stage(std::slice::from_ref(&receipt), false)
        .unwrap();
    for id in [steer, inject] {
        let reservations = active.reservations.lock();
        let reservation = &reservations[&id];
        assert_eq!(reservation.part_id, receipt.id);
        assert_eq!(reservation.input.id, id);
    }
    assert!(active
        .temporary_parts
        .lock()
        .view(&receipt, active.turn.id)
        .is_none());
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}
#[tokio::test]
async fn receive_queued_behind_exact_stop_cannot_reserve_input() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let branch = runtime.active[&context.session_id].turn.branch_id;
    let item = ItemId::new();
    runtime
        .send_user_input(
            branch,
            item,
            "queued steer".into(),
            None,
            ash_core::InputMode::Steer,
        )
        .await
        .unwrap();
    let store = runtime.store.clone();
    let gate = super::goal_tests::StoreGate::block(&store).await;
    let stop = store.cancel_execution(context.session_id, context.turn_id);
    tokio::pin!(stop);
    assert!(futures::poll!(&mut stop).is_pending());
    {
        let receive = runtime.receive_inputs(context.turn_id);
        tokio::pin!(receive);
        assert!(futures::poll!(&mut receive).is_pending());
        gate.open().await;
        stop.await.unwrap();
        assert!(matches!(
            receive.await,
            Err(AshError::App(AppError::Conflict))
        ));
    }
    assert!(runtime.active[&context.session_id]
        .reservations
        .lock()
        .is_empty());
    assert_pending(&store, item).await;
    runtime.tasks.abort_all();
    store.close().await.unwrap();
}

#[tokio::test]
async fn stopping_accepts_original_promoted_submission_retry_but_rejects_conflicts_and_new_inputs()
{
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let branch = runtime.active[&context.session_id].turn.branch_id;
    let input = ash_core::ItemId::new();
    runtime
        .send_user_input(
            branch,
            input,
            "next task".into(),
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    runtime
        .promote_input(branch, input, context.turn_id)
        .await
        .unwrap();
    assert!(runtime.active[&context.session_id]
        .promoted
        .contains(&input));

    runtime.stop_scope(context.session_id).await.unwrap();
    assert!(runtime.is_stopping(&runtime.active[&context.session_id].session));
    runtime
        .send_user_input(
            branch,
            input,
            "next task".into(),
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    assert!(matches!(
        runtime
            .send_user_input(
                branch,
                input,
                "next task".into(),
                None,
                ash_core::InputMode::Steer
            )
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        runtime
            .send_user_input(
                branch,
                input,
                "changed".into(),
                None,
                ash_core::InputMode::Followup
            )
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    let new_input = ash_core::ItemId::new();
    assert!(matches!(
        runtime
            .send_user_input(
                branch,
                new_input,
                "new task".into(),
                None,
                ash_core::InputMode::Followup
            )
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    assert!(matches!(
        runtime.store.item(new_input).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert_pending(&runtime.store, input).await;
    assert!(!runtime
        .store
        .dispatch_state(context.session_id)
        .await
        .unwrap()
        .is_enabled());
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn repeated_promotion_does_not_publish_or_advance_revision() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let branch = runtime.active[&context.session_id].turn.branch_id;
    let input = ash_core::ItemId::new();
    runtime
        .send_user_input(
            branch,
            input,
            "next task".into(),
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (watcher, mut receiver, _) = Watcher::new();
    runtime.store.observers.lock().watchers.insert(1, watcher);
    runtime
        .store
        .subscribe(
            1,
            Scope::Session {
                session_id: context.session_id,
            },
        )
        .await
        .unwrap();
    let before = runtime
        .store
        .session(context.session_id)
        .await
        .unwrap()
        .revision;
    runtime
        .promote_input(branch, input, context.turn_id)
        .await
        .unwrap();
    assert!(runtime.active[&context.session_id]
        .promoted
        .contains(&input));
    assert!(matches!(
        receiver.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    runtime
        .promote_input(branch, input, context.turn_id)
        .await
        .unwrap();
    assert_eq!(
        runtime
            .store
            .session(context.session_id)
            .await
            .unwrap()
            .revision,
        before
    );
    assert!(matches!(
        receiver.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn stopping_rejects_submission_header_conflicts_without_changing_the_item() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let branch = runtime.active[&context.session_id].turn.branch_id;
    let input = ash_core::ItemId::new();
    runtime
        .send_user_input(
            branch,
            input,
            "next task".into(),
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let original = runtime.store.item(input).await.unwrap();
    runtime.stop_scope(context.session_id).await.unwrap();
    assert!(matches!(
        runtime
            .send_user_input(
                branch,
                input,
                "next task".into(),
                None,
                ash_core::InputMode::Steer
            )
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert_eq!(runtime.store.item(input).await.unwrap(), original);
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn promotion_rejects_a_closed_or_different_execution_without_changing_the_input() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let branch = runtime.active[&context.session_id].turn.branch_id;
    let input = ash_core::ItemId::new();
    runtime
        .send_user_input(
            branch,
            input,
            "next task".into(),
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    assert!(matches!(
        runtime
            .promote_input(branch, input, ash_core::TurnId::new())
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    runtime.close_inbox(context.turn_id).unwrap();
    assert!(matches!(
        runtime.promote_input(branch, input, context.turn_id).await,
        Err(AshError::App(AppError::Conflict))
    ));
    let item = runtime.store.item(input).await.unwrap();
    assert!(matches!(
        &item.body,
        ash_core::ItemBody::Message {
            submission: Some(ash_core::Submission {
                original_mode: ash_core::InputMode::Followup,
                ..
            }),
            ..
        }
    ));
    assert_pending(&runtime.store, input).await;
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}
#[tokio::test(start_paused = true)]
async fn one_local_input_releases_all_waits_and_late_waits_without_consuming_it() {
    let (_dir, mut runtime, context, child) = inbox_fixture().await;
    let first = register_wait(&mut runtime, context.clone(), child.id).await;
    let mut other = child.clone();
    other.id = SessionId::new();
    other.selected_branch_id = BranchId::new();
    runtime.store.create_session(other.clone()).await.unwrap();
    runtime
        .store
        .send_mode(
            other.selected_branch_id,
            ash_core::ItemId::new(),
            "other work".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let second = register_wait(
        &mut runtime,
        ToolContext {
            part_id: PartId::new(),
            ..context.clone()
        },
        other.id,
    )
    .await;
    assert_eq!(runtime.agent_waits.len(), 2);
    let branch = runtime.active[&context.session_id].turn.branch_id;
    let (input, _) = runtime
        .store
        .send_mode(
            branch,
            ash_core::ItemId::new(),
            "question body".into(),
            Some(ash_core::Reference::Invocation {
                target: ash_core::InvocationRef {
                    session_id: context.session_id,
                    turn_id: context.turn_id,
                    tool_item_id: ash_core::ItemId::from(uuid::Uuid::from(context.part_id)),
                },
            }),
            None,
            ash_core::InputMode::Inject,
        )
        .await
        .unwrap();
    runtime.settle_agent_waits().await;
    assert_eq!(
        wait_reason(first.await.unwrap().unwrap()),
        "input_available"
    );
    assert_eq!(
        wait_reason(second.await.unwrap().unwrap()),
        "input_available"
    );
    let late = register_wait(&mut runtime, context, other.id).await;
    assert_eq!(wait_reason(late.await.unwrap().unwrap()), "input_available");
    assert!(runtime.agent_waits.is_empty());
    assert_pending(&runtime.store, input.id).await;
    runtime.store.close().await.unwrap();
}
#[tokio::test(start_paused = true)]
async fn wait_timeout_and_cancellation_do_not_cancel_the_target_or_keep_registrations() {
    let (_dir, mut runtime, context, child) = inbox_fixture().await;
    let timed = register_wait(&mut runtime, context.clone(), child.id).await;
    runtime.agent_waits[0].deadline = Instant::now();
    runtime.settle_agent_waits().await;
    assert_eq!(wait_reason(timed.await.unwrap().unwrap()), "timed_out");
    let abandoned = register_wait(&mut runtime, context.clone(), child.id).await;
    drop(abandoned);
    runtime.settle_agent_waits().await;
    assert!(runtime.agent_waits.is_empty());
    let cancelled = register_wait(&mut runtime, context.clone(), child.id).await;
    context.cancellation.cancel();
    runtime.settle_agent_waits().await;
    assert!(matches!(cancelled.await.unwrap(), Err(AshError::Cancelled)));
    assert!(runtime.agent_waits.is_empty());
    assert_eq!(
        runtime
            .store
            .inbox(child.selected_branch_id)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(runtime
        .store
        .dispatch_state(child.id)
        .await
        .unwrap()
        .is_enabled());
    runtime.store.close().await.unwrap();
}
#[tokio::test]
async fn closing_receiving_preserves_reports_and_followups_on_both_sides_of_the_boundary() {
    for task_before_close in [true, false] {
        let (_dir, mut runtime, context, _) = inbox_fixture().await;
        let branch = runtime.active[&context.session_id].turn.branch_id;
        let (report, _) = runtime
            .store
            .send_mode(
                branch,
                ash_core::ItemId::new(),
                "report during final response".into(),
                None,
                None,
                ash_core::InputMode::Inject,
            )
            .await
            .unwrap();
        let task_id = ash_core::ItemId::new();
        if task_before_close {
            runtime
                .send_user_input(
                    branch,
                    task_id,
                    "next task".into(),
                    None,
                    ash_core::InputMode::Followup,
                )
                .await
                .unwrap();
        }
        runtime.close_inbox(context.turn_id).unwrap();
        if !task_before_close {
            runtime
                .send_user_input(
                    branch,
                    task_id,
                    "next task".into(),
                    None,
                    ash_core::InputMode::Followup,
                )
                .await
                .unwrap();
        }
        assert!(runtime
            .store
            .dispatch_state(context.session_id)
            .await
            .unwrap()
            .is_enabled());
        assert!(runtime.receive_inputs(context.turn_id).await.is_err());
        assert!(runtime.active[&context.session_id]
            .reservations
            .lock()
            .is_empty());
        assert_pending(&runtime.store, report.id).await;
        assert_pending(&runtime.store, task_id).await;
        runtime.store.close().await.unwrap();
    }
}
#[tokio::test]
async fn a_reserved_input_cannot_be_withdrawn_and_only_its_receipt_can_confirm_it() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let branch = runtime.active[&context.session_id].turn.branch_id;
    let id = ash_core::ItemId::new();
    runtime
        .store
        .send_mode(
            branch,
            id,
            "later input".into(),
            None,
            None,
            ash_core::InputMode::Steer,
        )
        .await
        .unwrap();
    let second = ash_core::ItemId::new();
    runtime
        .store
        .send_mode(
            branch,
            second,
            "another input".into(),
            None,
            None,
            ash_core::InputMode::Steer,
        )
        .await
        .unwrap();
    let batch = runtime
        .receive_inputs(context.turn_id)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        runtime.store.withdraw(context.session_id, id).await,
        Err(AshError::App(AppError::Busy))
    ));
    let receipt = batch.part();
    let mut partial = receipt.clone();
    partial.body = PartBody::Received {
        input_ids: vec![id],
    };
    runtime.active.get_mut(&context.session_id).unwrap().staged = Some(vec![partial].into());
    let (reply, response) = oneshot::channel();
    runtime
        .commit(CommitRequest {
            turn_id: context.turn_id,
            part_ids: vec![receipt.id],
            usage: Usage::default(),
            reply,
        })
        .await
        .unwrap();
    assert!(matches!(
        response.await.unwrap(),
        Err(AshError::App(AppError::Conflict))
    ));
    assert_eq!(
        runtime.active[&context.session_id]
            .reservations
            .lock()
            .len(),
        2
    );
    assert_pending(&runtime.store, id).await;
    assert_pending(&runtime.store, second).await;
    runtime.active.get_mut(&context.session_id).unwrap().staged =
        Some(vec![receipt.clone()].into());
    let (reply, response) = oneshot::channel();
    runtime
        .commit(CommitRequest {
            turn_id: context.turn_id,
            part_ids: vec![receipt.id],
            usage: Usage::default(),
            reply,
        })
        .await
        .unwrap();
    response.await.unwrap().unwrap();
    assert!(runtime.active[&context.session_id]
        .reservations
        .lock()
        .is_empty());
    let turn_id = context.turn_id;
    let first = runtime.store.item(id).await.unwrap();
    let second = runtime.store.item(second).await.unwrap();
    assert_eq!(first.turn_id, turn_id);
    assert_eq!(second.turn_id, turn_id);
    assert!(matches!(runtime.store.turn(turn_id).await.unwrap().state,
        ash_core::TurnState::Running { consumed_through: Some(last), .. } if last == second.id));
    runtime.store.close().await.unwrap();
}
#[test]
fn tool_arguments_do_not_publish_steps_but_execution_phases_do() {
    let mut part = Part::new(ash_core::ItemBody::Tool {
        preview: Default::default(),
        call_id: ToolCallId::new(),
        name: "wait_agent".into(),
        progress: ToolProgress::Preparing {
            input_text: "{".into(),
        },
    });
    for (progress, changed) in [
        (
            ToolProgress::Preparing {
                input_text: "{}".into(),
            },
            false,
        ),
        (
            ToolProgress::Running {
                input: serde_json::json!({}),
            },
            true,
        ),
        (
            ToolProgress::Finished {
                input: serde_json::json!({}),
                result: Ok(ToolOutput::default()),
            },
            true,
        ),
    ] {
        let previous = part.clone();
        if let Some(ash_core::ItemBody::Tool {
            progress: current, ..
        }) = part.body.output_mut()
        {
            *current = progress;
        }
        assert_eq!(step_changed(Some(&previous), Some(&part)), changed);
    }
}

#[test]
fn summary_completion_publishes_the_result_with_the_same_part_identity() {
    let part = Part::new(ash_core::ItemBody::Summary {
        progress: ItemSummary::Running {
            started_at: "now".into(),
        },
    });
    let completed = Part {
        body: PartBody::Output(ash_core::ItemBody::Summary {
            progress: ItemSummary::Finished {
                text: "summary".into(),
                covered: TurnCursor::EndOfTurn {
                    turn_id: TurnId::new(),
                },
                elapsed_seconds: 1,
            },
        }),
        ..part.clone()
    };
    assert!(step_changed(Some(&part), Some(&completed)));
}

#[test]
fn reasoning_duration_and_text_do_not_publish_steps_but_rollback_does() {
    let part = Part::new(ash_core::ItemBody::Reasoning {
        text: "first".into(),
        elapsed_seconds: 0,
    });
    let updated = Part {
        body: PartBody::Output(ash_core::ItemBody::Reasoning {
            text: "first second".into(),
            elapsed_seconds: 2,
        }),
        ..part.clone()
    };
    assert!(!step_changed(Some(&part), Some(&updated)));
    assert!(step_changed(Some(&updated), None));
    assert!(!step_changed(None, None));
}

#[tokio::test]
async fn withdrawn_promotion_is_not_reserved_or_reintroduced() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let branch = runtime.active[&context.session_id].turn.branch_id;
    let id = ItemId::new();
    runtime
        .store
        .send_mode(
            branch,
            id,
            "promoted".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    runtime
        .promote_input(branch, id, context.turn_id)
        .await
        .unwrap();
    runtime
        .store
        .withdraw(context.session_id, id)
        .await
        .unwrap();
    assert!(runtime
        .receive_inputs(context.turn_id)
        .await
        .unwrap()
        .is_none());
    assert!(runtime.active[&context.session_id].promoted.is_empty());
    assert!(runtime.active[&context.session_id]
        .reservations
        .lock()
        .is_empty());
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn tool_interrupt_replay_does_not_pause_or_cancel_the_replacement_turn() {
    let (_dir, mut runtime, context, child) = inbox_fixture().await;
    let branch = child.selected_branch_id;
    let (_, original) = runtime
        .store
        .claim_dispatch(branch, None)
        .await
        .unwrap()
        .unwrap();
    let old = runtime.store.execution_cancellation(original.id);
    let settled = runtime
        .store
        .interrupt_tool_child(context.clone(), child.id, None)
        .await
        .unwrap();
    assert!(old.is_cancelled());
    assert!(!settled.is_cancelled());
    assert!(runtime
        .store
        .dispatch_state(child.id)
        .await
        .unwrap()
        .is_paused());
    runtime
        .store
        .finish_execution(original.id, TurnResult::Cancelled, Usage::default())
        .await
        .unwrap();
    runtime.store.retire_execution(original.id);
    runtime.track_stop(child.id);
    runtime.settle().await.unwrap();
    assert!(settled.is_cancelled());
    runtime
        .store
        .submit_user_input(
            branch,
            ItemId::new(),
            crate::storage::ValidatedInput::new("replacement".into()).unwrap(),
            None,
            ash_core::InputMode::Followup,
            None,
        )
        .await
        .unwrap();
    runtime
        .store
        .resume_dispatch_scope(context.session_id)
        .await
        .unwrap();
    let (_, replacement) = runtime
        .store
        .claim_dispatch(branch, None)
        .await
        .unwrap()
        .unwrap();
    let token = runtime.store.execution_cancellation(replacement.id);
    let replay = runtime
        .store
        .interrupt_tool_child(context, child.id, None)
        .await
        .unwrap();
    assert!(replay.is_cancelled());
    assert!(!token.is_cancelled());
    assert!(!runtime
        .store
        .dispatch_state(child.id)
        .await
        .unwrap()
        .is_paused());
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn a_blocked_claim_does_not_hold_up_another_session() {
    let (dir, mut runtime, _, _) = inbox_fixture().await;
    let slow = crate::tests::store_root(&runtime.store, dir.path()).await;
    let fast = crate::tests::store_root(&runtime.store, dir.path()).await;
    let branch = runtime
        .store
        .session(fast)
        .await
        .unwrap()
        .selected_branch_id;
    runtime
        .store
        .send_mode(
            branch,
            ItemId::new(),
            "fast".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (release, wait) = oneshot::channel::<()>();
    runtime.claiming.insert(slow);
    runtime.claims.spawn(async move {
        let _ = wait.await;
        (slow, Ok(None))
    });
    runtime.scan_dispatch = false;
    runtime.wake_dispatch(fast);
    runtime.dispatch().await.unwrap();
    let (id, claim) = tokio::time::timeout(Duration::from_secs(5), runtime.claims.join_next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(id, fast);
    runtime.finish_claim(id, claim).await.unwrap();
    assert!(runtime.active.contains_key(&fast));
    assert!(runtime.claiming.contains(&slow));
    let _ = release.send(());
    runtime.claims.abort_all();
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn stop_waits_for_committed_claim_and_cancels_it_before_install() {
    let (dir, mut runtime, _, _) = inbox_fixture().await;
    let id = crate::tests::store_root(&runtime.store, dir.path()).await;
    let branch = runtime.store.session(id).await.unwrap().selected_branch_id;
    runtime
        .store
        .send_mode(
            branch,
            ItemId::new(),
            "work".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    runtime.claiming.insert(id);
    let claim = Runtime::claim_session(&runtime.store, runtime.catalog.clone(), id)
        .await
        .unwrap();
    let turn = claim.as_ref().unwrap().turn.id;
    runtime.stop_scope(id).await.unwrap();
    runtime.settle().await.unwrap();
    assert!(runtime.stopping.contains_key(&id));
    assert!(runtime.store.drain_pending(id).await.unwrap());
    runtime.finish_claim(id, Ok(claim)).await.unwrap();
    assert!(runtime.active[&id].cancellation.is_cancelled());
    assert_eq!(runtime.active[&id].turn.id, turn);
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn wake_during_claim_is_rechecked_if_claim_does_not_start() {
    let (dir, mut runtime, _, _) = inbox_fixture().await;
    let id = crate::tests::store_root(&runtime.store, dir.path()).await;
    runtime.claiming.insert(id);
    runtime.scan_dispatch = false;
    runtime.wake_dispatch(id);
    runtime.dispatch().await.unwrap();
    assert!(runtime.claim_dirty.contains(&id));
    runtime.finish_claim(id, Ok(None)).await.unwrap();
    assert!(runtime.dispatch_targets.contains(&id));
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn idle_claim_does_not_resolve_or_persist_a_fallback_model() {
    let (dir, mut runtime, _, _) = inbox_fixture().await;
    let id = crate::tests::store_root(&runtime.store, dir.path()).await;
    let mut session = runtime.store.session(id).await.unwrap();
    session.config.model = ash_core::ModelId::new("missing/model");
    let revision = session.revision;
    runtime
        .store
        .update_session(session, revision)
        .await
        .unwrap();
    runtime
        .store
        .set_dispatch_state(id, storage::DispatchState::Queued)
        .await
        .unwrap();
    assert!(
        Runtime::claim_session(&runtime.store, runtime.catalog.clone(), id)
            .await
            .unwrap()
            .is_none()
    );
    let saved = runtime.store.session(id).await.unwrap();
    assert_eq!(saved.config.model.as_str(), "missing/model");
    assert_eq!(
        runtime.store.dispatch_state(id).await.unwrap(),
        storage::DispatchState::Idle
    );
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn exact_cancel_after_commit_before_install_is_not_lost() {
    let (dir, mut runtime, _, _) = inbox_fixture().await;
    let id = crate::tests::store_root(&runtime.store, dir.path()).await;
    let branch = runtime.store.session(id).await.unwrap().selected_branch_id;
    runtime
        .store
        .send_mode(
            branch,
            ItemId::new(),
            "work".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    runtime.claiming.insert(id);
    let claim = Runtime::claim_session(&runtime.store, runtime.catalog.clone(), id)
        .await
        .unwrap();
    let turn = claim.as_ref().unwrap().turn.id;
    runtime.store.cancel_execution(id, turn).await.unwrap();
    runtime.finish_claim(id, Ok(claim)).await.unwrap();
    assert!(runtime.active[&id].cancellation.is_cancelled());
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn queued_fallback_resolves_before_admission_and_preserves_old_provider_boundary() {
    let (dir, mut runtime, _, _) = inbox_fixture().await;
    let id = crate::tests::store_root(&runtime.store, dir.path()).await;
    let branch = runtime.store.session(id).await.unwrap().selected_branch_id;
    runtime
        .store
        .send_mode(
            branch,
            ItemId::new(),
            "first".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, old) = runtime
        .store
        .claim_authorized(branch, storage::StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    runtime
        .store
        .finish_execution(old.id, ash_core::TurnResult::Yielded, Usage::default())
        .await
        .unwrap();
    let mut session = runtime.store.session(id).await.unwrap();
    let revision = session.revision;
    session.config.model = ash_core::ModelId::new("missing/model");
    runtime
        .store
        .update_session(session, revision)
        .await
        .unwrap();
    runtime
        .store
        .send_mode(
            branch,
            ItemId::new(),
            "next".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let claim = Runtime::claim_session(&runtime.store, runtime.catalog.clone(), id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claim.session.config.model.as_str(), "p/m");
    assert_eq!(
        claim.session.revision,
        runtime.store.session(id).await.unwrap().revision
    );
    let floor = runtime.store.branch(branch).await.unwrap().provider_floor;
    assert_eq!(
        floor,
        Some(ash_core::ProviderBoundary::ThroughTurn { turn_id: old.id })
    );
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn shutdown_cancels_a_claim_committed_before_runtime_install() {
    let (dir, mut runtime, _, _) = inbox_fixture().await;
    let id = crate::tests::store_root(&runtime.store, dir.path()).await;
    let branch = runtime.store.session(id).await.unwrap().selected_branch_id;
    runtime
        .store
        .send_mode(
            branch,
            ItemId::new(),
            "work".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    runtime.claiming.insert(id);
    let claim = Runtime::claim_session(&runtime.store, runtime.catalog.clone(), id)
        .await
        .unwrap();
    assert!(claim.is_some());
    runtime.begin_shutdown(None);
    runtime.finish_claim(id, Ok(claim)).await.unwrap();
    assert!(runtime.active[&id].cancellation.is_cancelled());
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn in_flight_claims_reserve_execution_capacity() {
    let (_dir, mut runtime, _, _) = inbox_fixture().await;
    for _ in 0..31 {
        runtime.claiming.insert(SessionId::new());
    }
    assert!(runtime.at_capacity());
    runtime.claiming.clear();
    assert!(!runtime.at_capacity());
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
}
