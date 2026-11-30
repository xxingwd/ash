use super::*;
use ash_core::{ItemSummary, ToolCallId, ToolProgress, TurnCursor};

impl Runtime {
    async fn send_user_input(
        &mut self,
        branch_id: BranchId,
        item_id: ItemId,
        input: Input,
        in_reply_to: Option<ItemId>,
        mode: ash_core::InputMode,
    ) -> Result<()> {
        let (reply, received) = oneshot::channel();
        self.handle(Command::Send {
            branch_id,
            item_id,
            input,
            in_reply_to,
            mode,
            reply,
        })
        .await?;
        received.await.unwrap()
    }
}

#[tokio::test]
async fn committed_input_is_acknowledged_even_when_session_publication_fails() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let session = context.session_id;
    let branch = runtime.active[&session].turn.branch_id;
    let (watcher, mut events, _) = Watcher::new();
    runtime.watchers.insert(1, watcher);
    runtime
        .subscribe(
            1,
            1,
            Scope::Session {
                session_id: session,
            },
            crate::HistoryLimit::default(),
        )
        .await
        .unwrap();
    assert!(matches!(
        events.recv().await,
        Some(Observed::Snapshot { .. })
    ));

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
    assert!(runtime.publish_session(session).await.is_err());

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
    assert!(
        events.try_recv().is_err(),
        "replay must not publish a second change"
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
        "fixture/m".into(),
        Arc::new(models),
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
        Command::Projects { reply }
    }));
    let mut control = Box::pin(crate::app::request(&controls, &bytes, 1, |reply| {
        Command::Observer { reply }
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

#[test]
fn scheduler_wake_does_not_authorize_a_paused_queue() {
    let mut scheduler = Scheduler::default();
    let id = SessionId::new();
    scheduler.enable(id);
    scheduler.pause(id);

    scheduler.wake();

    assert!(scheduler.take_pending());
    assert!(scheduler.is_paused(&id));
    assert!(scheduler.permission(id).is_none());
    assert_eq!(scheduler.len(), 0);
}

#[tokio::test]
async fn process_baseline_and_later_operations_share_the_runtime_order() {
    use ash_agent::engine::PartChange;
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let (watcher, mut receiver, _) = Watcher::new();
    runtime.watchers.insert(1, watcher);
    runtime
        .subscribe(
            1,
            1,
            Scope::Session {
                session_id: context.session_id,
            },
            crate::HistoryLimit::default(),
        )
        .await
        .unwrap();
    assert!(matches!(
        receiver.recv().await,
        Some(Observed::Snapshot { .. })
    ));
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
    runtime
        .queue_read(PendingRead {
            observer: 1,
            registration: 1,
            request_id: "process".into(),
            request: crate::ReadRequest::Timeline {
                session_id: context.session_id,
                turn_id,
                position: crate::ItemPosition::Latest,
            },
        })
        .unwrap();
    // Events accepted while the request is queued belong in its baseline.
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
    let read = runtime.reads.pop_front().unwrap();
    runtime
        .read(
            read.observer,
            read.registration,
            read.request_id,
            read.request,
        )
        .await
        .unwrap();
    // Do not consume the baseline yet: subsequent events must remain behind it.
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
    let tool_id = ash_core::ItemId::from(uuid::Uuid::from(tool.id));
    let revoked_id = ash_core::ItemId::from(uuid::Uuid::from(revoked.id));
    #[derive(Debug, PartialEq, Eq)]
    enum ProcessEvent {
        Baseline,
        Append,
        Confirmed,
        Removed,
        Finished,
    }
    let mut events = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        match event {
            Observed::Page {
                page: crate::ReadPage::Timeline { page },
                ..
            } => {
                assert!(matches!(
                    &page.rows.iter().find_map(|row| match row { crate::TimelineRow::Item { item } if item.id == text_id => Some(&item.body), _ => None }).unwrap(),
                    crate::ItemPreview::Message { content, .. }
                        if matches!(content.as_slice(), [crate::MessageContentView::Text { text, .. }] if text == "first before baseline")
                ));
                assert!(page.rows.iter().any(|row| matches!(row, crate::TimelineRow::Group { start, .. } if start.item_id == tool_id)));
                events.push(ProcessEvent::Baseline);
            }
            Observed::Change { change, .. } => match change.as_ref() {
                Change::ItemUpdate { update } if update.item.id == text_id => {
                    match (&update.item.durability, &update.item.body) {
                        (
                            crate::ItemDurability::Temporary,
                            crate::ItemPreview::Message { content, .. },
                        ) if matches!(content.as_slice(), [crate::MessageContentView::Text { text, .. }] if text == "first before baseline after baseline") => {
                            events.push(ProcessEvent::Append)
                        }
                        (crate::ItemDurability::Confirmed, _) => {
                            events.push(ProcessEvent::Confirmed)
                        }
                        _ => {}
                    }
                }
                Change::ItemsRemoved { item_ids, .. } if item_ids.contains(&revoked_id) => {
                    events.push(ProcessEvent::Removed)
                }
                Change::TurnUpdate { update }
                    if matches!(
                        &update.state,
                        Some(ash_core::TurnState::Finished {
                            result: ash_core::TurnResult::Cancelled,
                            ..
                        })
                    ) =>
                {
                    events.push(ProcessEvent::Finished)
                }
                _ => {}
            },
            _ => {}
        }
    }
    assert_eq!(
        events,
        [
            ProcessEvent::Baseline,
            ProcessEvent::Append,
            ProcessEvent::Confirmed,
            ProcessEvent::Removed,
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
        .scheduler
        .authorize(context.session_id, storage::StartPermission::Resume);
    runtime.scheduler.enable(context.session_id);
    runtime.dispatch().await.unwrap();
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
        .claim_authorized(
            branch,
            runtime.scheduler.permission(context.session_id).unwrap()
        )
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
        .claim_authorized(
            branch,
            runtime.scheduler.permission(context.session_id).unwrap(),
        )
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
    let mut runtime = Runtime::new(store, resources, "p/m".into(), models);
    let task = runtime.tasks.spawn(std::future::pending());
    let cancellation = CancellationToken::new();
    let context = ToolContext {
        session_id: root,
        turn_id: execution.id,
        part_id: PartId::new(),
        cancellation: cancellation.clone(),
        deadline: None,
    };
    let mut temporary_parts = crate::active_parts::ActiveParts::default();
    temporary_parts.start_position = confirmed.last().map_or(0, |item| item.position + 1);
    let workspace = runtime.store.workspace(root).await.unwrap();
    runtime.active.insert(
        root,
        ActiveExecution {
            turn: execution,
            role: ExecutionRole::Ordinary,
            confirmed,
            temporary_parts,
            live_usage: Usage::default(),
            published_usage: Usage::default(),
            confirmed_stats: crate::StatsAccumulator::new(workspace.id, &workspace.directory),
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
    runtime.scheduler.enable(root);
    runtime.scheduler.enable(child.id);
    (dir, runtime, context, child)
}
async fn assert_pending(store: &Store, id: ash_core::ItemId) {
    let item = store.item(id).await.unwrap();
    assert!(matches!(store.turn(item.turn_id).await.unwrap().state,
        ash_core::TurnState::Pending { first_item } if first_item == id));
}

// cargo test -p ash-app --release --lib snapshot_scope_latency -- --ignored --nocapture
#[tokio::test]
#[ignore = "synthetic performance fixture"]
async fn snapshot_scope_latency() {
    let (dir, runtime, context, child) = inbox_fixture().await;
    let root = context.session_id;
    let unrelated_project = runtime
        .store
        .register_project(dir.path().join("unrelated"), None)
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
            80,
        ),
        (Scope::Session { session_id: root }, 64),
    ];
    for (scope, members) in scopes {
        for _ in 0..8 {
            assert_eq!(
                runtime
                    .snapshot(scope.clone())
                    .await
                    .unwrap()
                    .sessions
                    .len(),
                members
            );
        }
        let mut timings = Vec::new();
        for _ in 0..80 {
            let start = std::time::Instant::now();
            let snapshot = runtime.snapshot(scope.clone()).await.unwrap();
            timings.push(start.elapsed());
            std::hint::black_box(snapshot);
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
    let views = runtime.views(None, Some(context.session_id)).await.unwrap();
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
async fn project_and_session_snapshots_keep_their_full_scoped_views() {
    let (_dir, mut runtime, context, child) = inbox_fixture().await;
    let root = context.session_id;
    let live_usage = Usage {
        input_tokens: 11,
        output_tokens: 7,
        generation_ms: 3,
    };
    runtime.active.get_mut(&root).unwrap().live_usage = live_usage;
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
        .snapshot(Scope::Project {
            project_id: child.project_id,
        })
        .await
        .unwrap();
    let session = runtime
        .snapshot(Scope::Session {
            session_id: child.id,
        })
        .await
        .unwrap();
    let mut project_ids = [root, child.id, independent.id];
    project_ids.sort_unstable();
    assert_eq!(
        project
            .sessions
            .iter()
            .map(|view| view.session.id)
            .collect::<Vec<_>>(),
        project_ids
    );
    let mut tree_ids = [root, child.id];
    tree_ids.sort_unstable();
    assert_eq!(
        session
            .sessions
            .iter()
            .map(|view| view.session.id)
            .collect::<Vec<_>>(),
        tree_ids
    );
    for view in session.sessions {
        let single = runtime.view(view.session.id).await.unwrap();
        let project = project
            .sessions
            .iter()
            .find(|member| member.session.id == view.session.id)
            .unwrap();
        let expected = serde_json::to_value(single).unwrap();
        assert_eq!(serde_json::to_value(project).unwrap(), expected);
        assert_eq!(serde_json::to_value(&view).unwrap(), expected);
        if view.session.id == root {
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
    // A dropped future closes its reply without going through CancelWait or settle.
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
        let workspace = runtime.store.workspace(session.id).await.unwrap();
        runtime.active.insert(
            session.id,
            ActiveExecution {
                turn,
                role: ExecutionRole::Ordinary,
                confirmed: vec![first.as_ref().clone()],
                session,
                task_id: task.id(),
                cancellation: CancellationToken::new(),
                temporary_parts: Default::default(),
                live_usage: Usage::default(),
                published_usage: Usage::default(),
                confirmed_stats: crate::StatsAccumulator::new(workspace.id, &workspace.directory),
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

#[tokio::test]
async fn extension_save_invalidates_sources_even_when_the_caller_drops_its_reply() {
    use ash_core::Extension;
    let (dir, mut runtime, _, _) = inbox_fixture().await;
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
    let before = runtime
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
    let (reply, response) = oneshot::channel();
    drop(response);
    runtime
        .handle(Command::SaveExtensions { config, reply })
        .await
        .unwrap();
    let after = runtime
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
            crate::waiting::WaitArgs {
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
    active.temporary_parts.put(receipt, true).unwrap();
    active
        .temporary_parts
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
    active.temporary_parts.put(later.clone(), true).unwrap();
    assert_eq!(
        active.current_step().unwrap().id,
        ash_core::ItemId::from(uuid::Uuid::from(later.id))
    );
    active.temporary_parts.clear(true);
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
        .stage(std::slice::from_ref(&receipt), false)
        .unwrap();
    for id in [steer, inject] {
        let reservation = &active.reservations[&id];
        assert_eq!(reservation.part_id, receipt.id);
        assert_eq!(reservation.input.id, id);
    }
    assert!(active
        .temporary_parts
        .view(&receipt, active.turn.id)
        .is_none());
    runtime.tasks.abort_all();
    runtime.store.close().await.unwrap();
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

    runtime.stop_scope(context.session_id, None);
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
    assert!(!runtime.scheduler.is_enabled(&context.session_id));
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
    runtime.watchers.insert(1, watcher);
    runtime
        .subscribe(
            1,
            1,
            Scope::Session {
                session_id: context.session_id,
            },
            crate::HistoryLimit::default(),
        )
        .await
        .unwrap();
    assert!(matches!(
        receiver.recv().await,
        Some(Observed::Snapshot { .. })
    ));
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
    runtime.stop_scope(context.session_id, None);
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
    runtime.scheduler.enable(other.id);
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
    assert!(runtime.scheduler.is_enabled(&child.id));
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
        assert!(runtime.scheduler.is_enabled(&context.session_id));
        assert!(runtime.receive_inputs(context.turn_id).await.is_err());
        assert!(runtime.active[&context.session_id].reservations.is_empty());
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
        runtime.withdraw(context.session_id, id).await,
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
    assert_eq!(runtime.active[&context.session_id].reservations.len(), 2);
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
    assert!(runtime.active[&context.session_id].reservations.is_empty());
    let turn_id = context.turn_id;
    let first = runtime.store.item(id).await.unwrap();
    let second = runtime.store.item(second).await.unwrap();
    assert_eq!(first.turn_id, turn_id);
    assert_eq!(second.turn_id, turn_id);
    assert!(matches!(runtime.store.turn(turn_id).await.unwrap().state,
        ash_core::TurnState::Running { consumed_through: Some(last), .. } if last == second.id));
    runtime.store.close().await.unwrap();
}
#[tokio::test]
async fn cancelling_a_queued_read_publishes_one_error_and_never_registers_its_range() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let config = Arc::new(AppConfig {
        data_dir: dir.path().into(),
        ..Default::default()
    });
    let (sender, _) = mpsc::channel(1);
    let resources = Arc::new(Resources::new(
        config,
        sender.downgrade(),
        Arc::new(Semaphore::new(1024)),
        crate::Harness::default(),
    ));
    let models = Arc::new(Models::from_config(serde_json::from_value(serde_json::json!({"providers":{"fixture":{"api_key":"fixture","models":{"m":{"protocol":"openai","context_window":200000}}}}})).unwrap()).unwrap());
    let mut runtime = Runtime::new(store, resources, String::new(), models);
    let (mut watcher, mut receiver, _) = Watcher::new();
    watcher.scopes.insert(
        7,
        (
            Scope::Session {
                session_id: SessionId::new(),
            },
            None,
            crate::HistoryLimit::default(),
        ),
    );
    runtime.watchers.insert(1, watcher);
    runtime
        .queue_read(PendingRead {
            observer: 1,
            registration: 7,
            request_id: "cancelled".into(),
            request: crate::ReadRequest::Queue {
                branch_id: BranchId::new(),
                after: None,
            },
        })
        .unwrap();
    for _ in 0..2 {
        let (reply, result) = oneshot::channel();
        runtime
            .handle(Command::CancelRead {
                observer: 1,
                registration: 7,
                request_id: "cancelled".into(),
                reply,
            })
            .await
            .unwrap();
        result.await.unwrap().unwrap();
    }
    assert!(runtime.reads.is_empty());
    assert!(runtime.watchers[&1].ranges.is_empty());
    assert!(matches!(
        receiver.recv().await,
        Some(Observed::Page {
            page: crate::ReadPage::Error {
                error: crate::ReadError {
                    kind: AppError::ReadCancelled,
                    ..
                }
            },
            ..
        })
    ));
    assert!(receiver.try_recv().is_err());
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
