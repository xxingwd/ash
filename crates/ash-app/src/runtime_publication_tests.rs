//! Publication ownership characterization. Explicit flush calls exercise the same
//! handler as the timer; these tests do not pretend to run Runtime's select loop.
use super::step_tests::inbox_fixture;
use super::*;
use crate::observation::Watcher;
use ash_agent::engine::PartChange;

async fn observe(runtime: &mut Runtime, id: u64, session: SessionId) -> mpsc::Receiver<Observed> {
    let (watcher, receiver, _) = Watcher::new();
    runtime.store.observers.lock().watchers.insert(id, watcher);
    runtime
        .store
        .subscribe(
            id,
            Scope::Session {
                session_id: session,
            },
        )
        .await
        .unwrap();
    receiver
}
fn updates(receiver: &mut mpsc::Receiver<Observed>) -> Vec<Change> {
    let mut updates = vec![];
    while let Ok(event) = receiver.try_recv() {
        if let Observed::Change { change, .. } = event {
            if matches!(
                change.as_ref(),
                Change::ItemsChanged { .. }
                    | Change::TurnChanged { .. }
                    | Change::ItemsRemoved { .. }
            ) {
                updates.push(change.as_ref().clone());
            }
        }
    }
    updates
}
fn item_id(part: &Part) -> ash_core::ItemId {
    ash_core::ItemId::from(uuid::Uuid::from(part.id))
}
async fn change(runtime: &mut Runtime, turn_id: TurnId, changes: Vec<PartChange>, usage: Usage) {
    runtime
        .engine_event(EngineEvent::Change {
            turn_id,
            changes,
            usage,
        })
        .await
        .unwrap();
}
async fn confirm(runtime: &mut Runtime, turn_id: TurnId, parts: Vec<Part>) {
    runtime
        .engine_event(EngineEvent::Stage {
            turn_id,
            parts: parts.clone().into(),
        })
        .await
        .unwrap();
    let (reply, result) = oneshot::channel();
    runtime
        .commit(CommitRequest {
            turn_id,
            part_ids: parts.iter().map(|part| part.id).collect(),
            usage: Usage::default(),
            reply,
        })
        .await
        .unwrap();
    result.await.unwrap().unwrap();
}
async fn turn_view(runtime: &Runtime, session: SessionId, turn: TurnId) -> Arc<crate::TurnView> {
    let branch = runtime
        .store
        .session(session)
        .await
        .unwrap()
        .selected_branch_id;
    runtime
        .store
        .history_page(
            session,
            branch,
            crate::HistoryPosition::Anchor { turn_id: turn },
            crate::HistoryLimit::new(1).unwrap(),
        )
        .await
        .unwrap()
        .turns
        .remove(0)
}
async fn close(mut runtime: Runtime) {
    runtime.tasks.abort_all();
    while runtime.tasks.join_next().await.is_some() {}
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn reconnect_reads_live_tail_without_forcing_flush_and_confirmation_never_repeats_operations()
{
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let mut old = observe(&mut runtime, 1, context.session_id).await;
    let confirmed = Part::text("confirmed prefix");
    confirm(&mut runtime, context.turn_id, vec![confirmed.clone()]).await;
    updates(&mut old);
    let temporary = Part::text("temporary");
    change(
        &mut runtime,
        context.turn_id,
        vec![PartChange::Put(Box::new(temporary.clone()))],
        Usage::default(),
    )
    .await;
    let (watcher, mut fresh, _) = Watcher::new();
    runtime.store.observers.lock().watchers.insert(2, watcher);
    runtime
        .store
        .subscribe(
            2,
            Scope::Session {
                session_id: context.session_id,
            },
        )
        .await
        .unwrap();
    assert!(
        updates(&mut old).is_empty(),
        "subscription does not flush Runtime"
    );
    let live = runtime.active[&context.session_id]
        .temporary_parts
        .lock()
        .view(&temporary, context.turn_id)
        .unwrap();
    assert_eq!(live.durability, crate::ItemDurability::Temporary);
    assert!(
        fresh.try_recv().is_err(),
        "subscription has no implicit baseline"
    );
    let branch = runtime.active[&context.session_id].turn.branch_id;
    let page = runtime
        .store
        .timeline_page(
            context.session_id,
            context.session_id,
            branch,
            context.turn_id,
            crate::ItemPosition::Latest,
        )
        .await
        .unwrap();
    assert!(page.rows.iter().any(
        |row| matches!(row, crate::TimelineRow::Item { item } if item.id == item_id(&confirmed)
        && item.durability == crate::ItemDurability::Confirmed)
    ));
    runtime.flush_messages();
    for receiver in [&mut old, &mut fresh] {
        let published = updates(receiver);
        assert!(published.iter().any(|change| matches!(change, Change::ItemsChanged { item_ids, .. } if item_ids.contains(&item_id(&temporary)))));
    }
    assert!(runtime.next_message_update.is_none());
    let mut temporary = temporary;
    if let Some(ash_core::ItemBody::Message { content, .. }) = temporary.body.output_mut() {
        let [ash_core::MessageContent::Text { text }] = content.as_mut_slice() else {
            panic!("expected text")
        };
        text.push_str(" appended");
    }
    change(
        &mut runtime,
        context.turn_id,
        vec![PartChange::Append {
            part_id: temporary.id,
            text: " appended".into(),
        }],
        Usage::default(),
    )
    .await;
    runtime.flush_messages();
    let live = runtime.active[&context.session_id]
        .temporary_parts
        .lock()
        .view(&temporary, context.turn_id)
        .unwrap();
    assert_eq!(live.durability, crate::ItemDurability::Temporary);
    assert!(
        matches!(&live.body, crate::ItemPreview::Message { content, .. } if matches!(content.as_slice(), [crate::MessageContentView::Text { text, .. }] if text == "temporary appended"))
    );
    confirm(&mut runtime, context.turn_id, vec![temporary.clone()]).await;
    let confirmed = runtime
        .store
        .item_overviews(
            context.session_id,
            context.session_id,
            branch,
            context.turn_id,
            vec![item_id(&temporary)],
        )
        .await
        .unwrap();
    assert_eq!(confirmed[0].durability, crate::ItemDurability::Confirmed);
    for receiver in [&mut old, &mut fresh] {
        let published = updates(receiver);
        let count = published.iter().filter(|change| matches!(change, Change::ItemsChanged { item_ids, .. } if item_ids.contains(&item_id(&temporary)))).count();
        assert_eq!(count, 2, "pending append must publish before confirmation");
    }
    runtime.flush_messages();
    assert!(updates(&mut old).is_empty());
    assert!(updates(&mut fresh).is_empty());
    assert!(runtime.next_message_update.is_none());
    close(runtime).await;
}

#[tokio::test]
async fn completion_flushes_then_revokes_temporary_tail_without_timer_resurrection() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let mut receiver = observe(&mut runtime, 1, context.session_id).await;
    let part = Part::text("unconfirmed tail");
    change(
        &mut runtime,
        context.turn_id,
        vec![PartChange::Put(Box::new(part.clone()))],
        Usage::default(),
    )
    .await;
    let task_id = runtime.active[&context.session_id].task_id;
    runtime
        .completed(Ok((
            task_id,
            engine::ExecutionOutcome {
                turn_id: context.turn_id,
                result: TurnResult::Cancelled,
                usage: Usage::default(),
            },
        )))
        .await
        .unwrap();
    let published = updates(&mut receiver);
    let inserted = published.iter().position(|change| matches!(change, Change::ItemsChanged { item_ids, .. } if item_ids.contains(&item_id(&part)))).unwrap();
    let removed = published.iter().position(|change| matches!(change, Change::ItemsRemoved { item_ids, .. } if item_ids.contains(&item_id(&part)))).unwrap();
    let finished = published
        .iter()
        .enumerate()
        .skip(removed + 1)
        .find_map(|(index, change)| {
            matches!(change, Change::TurnChanged { turn_id, .. } if *turn_id == context.turn_id)
                .then_some(index)
        })
        .unwrap();
    assert!(matches!(
        turn_view(&runtime, context.session_id, context.turn_id)
            .await
            .state,
        TurnState::Finished {
            result: TurnResult::Cancelled,
            ..
        }
    ));
    assert!(inserted < removed && removed < finished);
    assert!(!runtime.active.contains_key(&context.session_id));
    assert!(runtime.next_message_update.is_none());
    runtime.schedule_update();
    runtime.flush_messages();
    assert!(updates(&mut receiver).is_empty());
    assert!(runtime.next_message_update.is_none());
    assert!(!runtime
        .store
        .items(context.turn_id)
        .await
        .unwrap()
        .iter()
        .any(|item| item.id == item_id(&part)));
    close(runtime).await;
}

#[tokio::test]
async fn old_execution_events_do_not_change_current_publication_in_the_same_session() {
    let (_dir, mut runtime, mut context, _) = inbox_fixture().await;
    let stale = context.turn_id;
    let mut active = runtime.active.remove(&context.session_id).unwrap();
    runtime
        .store
        .finish_execution(stale, ash_core::TurnResult::Cancelled, Usage::default())
        .await
        .unwrap();
    runtime
        .store
        .send_mode(
            active.turn.branch_id,
            ash_core::ItemId::new(),
            "next execution".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (first, turn) = runtime
        .store
        .claim_authorized(active.turn.branch_id, storage::StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    context.turn_id = turn.id;
    active.turn = turn;
    active.confirmed = vec![first.as_ref().clone()];
    *active.temporary_parts.lock() = Default::default();
    active.temporary_parts.lock().start_position = 1;
    // The fixture task is inert; reuse its slot for the next real Store claim.
    runtime.active.insert(context.session_id, active);
    let mut receiver = observe(&mut runtime, 1, context.session_id).await;
    let current = Part::text("current execution");
    change(
        &mut runtime,
        context.turn_id,
        vec![PartChange::Put(Box::new(current.clone()))],
        Usage::default(),
    )
    .await;
    runtime.flush_messages();
    updates(&mut receiver);
    change(
        &mut runtime,
        stale,
        vec![PartChange::Put(Box::new(Part::text("obsolete")))],
        Usage {
            input_tokens: 900,
            ..Default::default()
        },
    )
    .await;
    runtime
        .engine_event(EngineEvent::Tool {
            turn_id: TurnId::from(uuid::Uuid::from(stale)),
            part: Box::new(Part::text("obsolete tool")),
        })
        .await
        .unwrap();
    assert!(matches!(
        runtime
            .engine_event(EngineEvent::Stage {
                turn_id: TurnId::from(uuid::Uuid::from(stale)),
                parts: vec![Part::text("obsolete stage")].into()
            })
            .await,
        Ok(())
    ));
    runtime.flush_messages();
    assert!(updates(&mut receiver).is_empty());
    let active = &runtime.active[&context.session_id];
    assert_eq!(active.temporary_parts.lock().parts, vec![current]);
    assert_eq!(active.live_usage(), Usage::default());
    assert!(active.staged.is_none());
    assert!(runtime.next_message_update.is_none());
    close(runtime).await;
}

#[tokio::test]
async fn usage_only_changes_publish_metadata_without_parts_and_do_not_postpone_the_deadline() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let mut receiver = observe(&mut runtime, 1, context.session_id).await;
    change(
        &mut runtime,
        context.turn_id,
        vec![],
        Usage {
            input_tokens: 1,
            ..Default::default()
        },
    )
    .await;
    let deadline = runtime
        .next_message_update
        .expect("metadata-only changes require publication");
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(25)).await;
    change(
        &mut runtime,
        context.turn_id,
        vec![],
        Usage {
            input_tokens: 2,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(runtime.next_message_update, Some(deadline));
    tokio::time::advance(Duration::from_millis(25)).await;
    assert!(Instant::now() >= deadline);
    runtime.flush_messages();
    tokio::time::resume();
    let published = updates(&mut receiver);
    assert!(
        matches!(published.as_slice(), [Change::TurnChanged { turn_id, .. }] if *turn_id == context.turn_id)
    );
    assert!(
        matches!(turn_view(&runtime, context.session_id, context.turn_id).await.state, TurnState::Running { usage, .. } if usage.input_tokens == 2)
    );
    assert!(runtime.active[&context.session_id]
        .temporary_parts
        .lock()
        .parts
        .is_empty());
    runtime.schedule_update();
    runtime.flush_messages();
    assert!(updates(&mut receiver).is_empty());
    assert!(runtime.next_message_update.is_none());
    close(runtime).await;
}

#[tokio::test]
async fn timeline_streams_all_items_without_invalidating_on_body_only_changes() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let mut receiver = observe(&mut runtime, 1, context.session_id).await;
    let reasoning = Part::new(ash_core::ItemBody::Reasoning {
        text: "thinking".into(),
        elapsed_seconds: 0,
    });
    let answer = Part::text("answer");
    change(
        &mut runtime,
        context.turn_id,
        vec![
            PartChange::Put(Box::new(reasoning.clone())),
            PartChange::Put(Box::new(answer.clone())),
        ],
        Usage::default(),
    )
    .await;
    runtime.flush_messages();
    while receiver.try_recv().is_ok() {}
    let branch = runtime.active[&context.session_id].turn.branch_id;
    let page = runtime
        .store
        .timeline_page(
            context.session_id,
            context.session_id,
            branch,
            context.turn_id,
            crate::ItemPosition::Latest,
        )
        .await
        .unwrap();
    let (group_start, group_end) = page
        .rows
        .iter()
        .find_map(|row| match row {
            crate::TimelineRow::Group {
                start,
                end,
                active: true,
                ..
            } => Some((*start, *end)),
            _ => None,
        })
        .expect("active group");
    let members = runtime
        .store
        .group_items_page(
            context.session_id,
            context.session_id,
            branch,
            context.turn_id,
            crate::ItemGroup {
                start: group_start,
                end: group_end,
            },
            crate::ItemPosition::Latest,
        )
        .await
        .unwrap();
    assert!(members
        .items
        .iter()
        .any(|item| item.id == item_id(&reasoning)));
    assert_eq!(
        (members.range.start, members.range.end),
        (group_start.position, group_end.position + 1)
    );
    assert!(page
        .rows
        .iter()
        .any(|row| matches!(row,crate::TimelineRow::Item {item} if item.id==item_id(&answer))));
    change(
        &mut runtime,
        context.turn_id,
        vec![
            PartChange::Append {
                part_id: reasoning.id,
                text: " more".into(),
            },
            PartChange::Append {
                part_id: answer.id,
                text: " more".into(),
            },
        ],
        Usage::default(),
    )
    .await;
    runtime.flush_messages();
    let mut direct = false;
    let mut folded = false;
    while let Ok(event) = receiver.try_recv() {
        if let Observed::Change { change, .. } = event {
            match change.as_ref() {
                Change::TimelineChanged { .. } => {
                    panic!("ordinary tokens must not invalidate timeline")
                }
                Change::ItemsChanged { item_ids, .. } => {
                    folded |= item_ids.contains(&item_id(&reasoning));
                    direct |= item_ids.contains(&item_id(&answer));
                }
                _ => {}
            }
        }
    }
    assert!(direct && folded);
    change(
        &mut runtime,
        context.turn_id,
        vec![PartChange::FinishReasoning {
            part_id: reasoning.id,
            elapsed_seconds: 1,
        }],
        Usage::default(),
    )
    .await;
    runtime.flush_messages();
    let mut changed = false;
    while let Ok(event) = receiver.try_recv() {
        if matches!(event,Observed::Change {change,..} if matches!(change.as_ref(),Change::TimelineChanged {..}))
        {
            changed = true;
        }
    }
    assert!(changed, "phase transition must invalidate timeline");
    let mut finished_reasoning = reasoning;
    finished_reasoning.body = PartBody::Output(ash_core::ItemBody::Reasoning {
        text: "thinking more".into(),
        elapsed_seconds: 1,
    });
    let mut finished_answer = answer;
    finished_answer.body =
        PartBody::Output(Part::assistant_message(ash_core::MessageContent::Text {
            text: "answer more".into(),
        }));
    confirm(
        &mut runtime,
        context.turn_id,
        vec![finished_reasoning, finished_answer],
    )
    .await;
    while let Ok(event) = receiver.try_recv() {
        assert!(
            !matches!(event, Observed::Change { change, .. } if matches!(change.as_ref(), Change::TimelineChanged { .. })),
            "confirmation with unchanged grouping must not invalidate timeline"
        );
    }
    close(runtime).await;
}

#[tokio::test]
async fn history_overlay_exposes_only_the_actual_final_public_text() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let answer = Part::text("middle answer");
    let reasoning = Part::new(ash_core::ItemBody::Reasoning {
        text: "later step".into(),
        elapsed_seconds: 0,
    });
    change(
        &mut runtime,
        context.turn_id,
        vec![
            PartChange::Put(Box::new(answer.clone())),
            PartChange::Put(Box::new(reasoning)),
        ],
        Usage::default(),
    )
    .await;
    let branch = runtime
        .store
        .session(context.session_id)
        .await
        .unwrap()
        .selected_branch_id;
    let page = runtime
        .store
        .history_page(
            context.session_id,
            branch,
            crate::HistoryPosition::Latest,
            crate::HistoryLimit::default(),
        )
        .await
        .unwrap();
    assert!(!page.items.iter().any(|item| item.id == item_id(&answer)));
    let blank = Part::text("   ");
    change(
        &mut runtime,
        context.turn_id,
        vec![PartChange::Put(Box::new(blank.clone()))],
        Usage::default(),
    )
    .await;
    let page = runtime
        .store
        .history_page(
            context.session_id,
            branch,
            crate::HistoryPosition::Latest,
            crate::HistoryLimit::default(),
        )
        .await
        .unwrap();
    assert!(page.items.iter().any(|item| item.id == item_id(&blank)));
    assert!(!page.items.iter().any(|item| item.id == item_id(&answer)));
    let image = Part::new(Part::assistant_message(ash_core::MessageContent::Image {
        media_type: "image/png".into(),
        data: vec![1, 2, 3].into(),
        alt: None,
    }));
    change(
        &mut runtime,
        context.turn_id,
        vec![PartChange::Put(Box::new(image.clone()))],
        Usage::default(),
    )
    .await;
    let page = runtime
        .store
        .history_page(
            context.session_id,
            branch,
            crate::HistoryPosition::Latest,
            crate::HistoryLimit::default(),
        )
        .await
        .unwrap();
    assert!(page.items.iter().any(|item| item.id == item_id(&image)));
    assert!(!page.items.iter().any(|item| item.id == item_id(&blank)));
    close(runtime).await;
}

#[tokio::test]
async fn output_presence_tracks_stream_visibility_and_revocation_without_token_updates() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let mut receiver = observe(&mut runtime, 1, context.session_id).await;
    let part = Part::text("   ");
    change(
        &mut runtime,
        context.turn_id,
        vec![PartChange::Put(Box::new(part.clone()))],
        Usage::default(),
    )
    .await;
    runtime.flush_messages();
    assert!(!updates(&mut receiver)
        .iter()
        .any(|c| matches!(c, Change::TurnChanged { .. })));
    assert!(
        !turn_view(&runtime, context.session_id, context.turn_id)
            .await
            .has_output
    );
    change(
        &mut runtime,
        context.turn_id,
        vec![PartChange::Append {
            part_id: part.id,
            text: "x".into(),
        }],
        Usage::default(),
    )
    .await;
    runtime.flush_messages();
    assert!(updates(&mut receiver)
        .iter()
        .any(|c| matches!(c, Change::TurnChanged { .. })));
    assert!(
        turn_view(&runtime, context.session_id, context.turn_id)
            .await
            .has_output
    );
    change(
        &mut runtime,
        context.turn_id,
        vec![PartChange::Append {
            part_id: part.id,
            text: "y".into(),
        }],
        Usage::default(),
    )
    .await;
    runtime.flush_messages();
    assert!(!updates(&mut receiver)
        .iter()
        .any(|c| matches!(c, Change::TurnChanged { .. })));
    assert!(
        turn_view(&runtime, context.session_id, context.turn_id)
            .await
            .has_output
    );
    change(
        &mut runtime,
        context.turn_id,
        vec![PartChange::Clear],
        Usage::default(),
    )
    .await;
    runtime.flush_messages();
    assert!(updates(&mut receiver)
        .iter()
        .any(|c| matches!(c, Change::TurnChanged { .. })));
    assert!(
        !turn_view(&runtime, context.session_id, context.turn_id)
            .await
            .has_output
    );
    close(runtime).await;
}

#[tokio::test]
async fn turn_stats_follow_confirmed_tools_without_loading_the_directory() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let mut receiver = observe(&mut runtime, 1, context.session_id).await;
    let message = context.turn_id;
    let turn = message;
    let edit = |path: &str| {
        Part::new(ash_core::ItemBody::Tool {
            call_id: ash_core::ToolCallId::new(),
            name: "edit".into(),
            preview: Box::new(ash_core::ToolPreview {
                resource: Some(ash_core::ToolResource::Edit { path: path.into() }),
                ..Default::default()
            }),
            progress: ash_core::ToolProgress::Finished {
                input: serde_json::json!({"path": path}),
                result: Ok(ToolOutput::default()),
            },
        })
    };
    let stats = |tool_calls| crate::TurnStats {
        tool_calls,
        edited_files: Some(1),
        coverage: crate::StatsCoverage::Complete,
    };
    for (count, path) in [(1, "src/a.rs"), (2, "./src/../src/a.rs")] {
        let part = edit(path);
        change(
            &mut runtime,
            message,
            vec![PartChange::Put(Box::new(part.clone()))],
            Usage::default(),
        )
        .await;
        runtime.flush_messages();
        updates(&mut receiver);
        let prior = turn_view(&runtime, context.session_id, turn).await;
        assert_eq!(prior.stats.as_ref().unwrap().tool_calls, count - 1);
        confirm(&mut runtime, message, vec![part]).await;
        assert!(updates(&mut receiver)
            .iter()
            .any(|c| matches!(c, Change::TurnChanged { .. })));
        assert_eq!(
            turn_view(&runtime, context.session_id, turn).await.stats,
            Some(stats(count))
        );
    }
    let staged = edit("src/other.rs");
    change(
        &mut runtime,
        message,
        vec![PartChange::Put(Box::new(staged.clone()))],
        Usage::default(),
    )
    .await;
    let active = &runtime.active[&context.session_id];
    let (task_id, branch) = (active.task_id, active.turn.branch_id);
    runtime
        .completed(Ok((
            task_id,
            engine::ExecutionOutcome {
                turn_id: turn,
                result: TurnResult::Cancelled,
                usage: Usage::default(),
            },
        )))
        .await
        .unwrap();
    let changes = updates(&mut receiver);
    assert!(changes.iter().any(|c| matches!(c, Change::ItemsRemoved { item_ids, .. } if item_ids.contains(&item_id(&staged)))));
    assert!(changes
        .iter()
        .any(|c| matches!(c, Change::TurnChanged { turn_id, .. } if *turn_id == turn)));
    assert!(matches!(
        turn_view(&runtime, context.session_id, turn).await.state,
        TurnState::Finished { .. }
    ));
    let history = runtime
        .store
        .history_page(
            context.session_id,
            branch,
            crate::HistoryPosition::Latest,
            crate::HistoryLimit::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        history
            .turns
            .iter()
            .find(|view| view.id == turn)
            .unwrap()
            .stats,
        Some(stats(2))
    );
    close(runtime).await;
}

#[tokio::test]
async fn oversized_scope_wide_update_burst_closes_observer_instead_of_dropping_events() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let (watcher, receiver, closed) = Watcher::new();
    let mut observer = crate::observation::Observer {
        id: 1,
        receiver,
        closed,
        closed_seen: false,
    };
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
    // Identity invalidations coalesce a batch into one small notification. A
    // genuinely unconsumed stream must still close rather than drop changes.
    let part = Part::text("x");
    change(
        &mut runtime,
        context.turn_id,
        vec![PartChange::Put(Box::new(part.clone()))],
        Usage::default(),
    )
    .await;
    runtime.flush_messages();
    for _ in 0..140 {
        change(
            &mut runtime,
            context.turn_id,
            vec![PartChange::Append {
                part_id: part.id,
                text: "x".into(),
            }],
            Usage::default(),
        )
        .await;
        runtime.flush_messages();
    }
    assert!(matches!(
        observer.recv().await,
        Some(Observed::Closed {
            reason: AppError::Overloaded
        })
    ));
    assert!(observer.recv().await.is_none());
    assert!(!runtime.store.observers.lock().watchers.contains_key(&1));
    close(runtime).await;
}

#[tokio::test]
async fn timeline_and_group_project_only_selected_temporary_rows() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let mut receiver = observe(&mut runtime, 1, context.session_id).await;
    let mut parts = (0..120)
        .map(|i| {
            Part::new(ash_core::ItemBody::Reasoning {
                text: format!("reason {i}"),
                elapsed_seconds: 0,
            })
        })
        .collect::<Vec<_>>();
    parts.extend((0..120).map(|i| Part::text(format!("answer {i}"))));
    change(
        &mut runtime,
        context.turn_id,
        parts
            .iter()
            .cloned()
            .map(|part| PartChange::Put(Box::new(part)))
            .collect(),
        Usage::default(),
    )
    .await;
    runtime.flush_messages();
    while receiver.try_recv().is_ok() {}
    let active = &runtime.active[&context.session_id];
    active
        .temporary_parts
        .lock()
        .projection_count
        .store(0, std::sync::atomic::Ordering::Relaxed);
    let branch = runtime.active[&context.session_id].turn.branch_id;
    let page = runtime
        .store
        .timeline_page(
            context.session_id,
            context.session_id,
            branch,
            context.turn_id,
            crate::ItemPosition::Latest,
        )
        .await
        .unwrap();
    assert_eq!(page.rows.len(), 50);
    assert_eq!(
        runtime.active[&context.session_id]
            .temporary_parts
            .lock()
            .projection_count
            .load(std::sync::atomic::Ordering::Relaxed),
        50
    );
    let cursor = crate::ItemCursor {
        turn_id: context.turn_id,
        item_id: item_id(&parts[0]),
        position: 1,
    };
    runtime.active[&context.session_id]
        .temporary_parts
        .lock()
        .projection_count
        .store(0, std::sync::atomic::Ordering::Relaxed);
    let branch = runtime.active[&context.session_id].turn.branch_id;
    let page = runtime
        .store
        .timeline_page(
            context.session_id,
            context.session_id,
            branch,
            context.turn_id,
            crate::ItemPosition::Anchor { cursor },
        )
        .await
        .unwrap();
    let (start, end) = page
        .rows
        .iter()
        .find_map(|row| match row {
            crate::TimelineRow::Group { start, end, .. } => Some((*start, *end)),
            _ => None,
        })
        .unwrap();
    runtime.active[&context.session_id]
        .temporary_parts
        .lock()
        .projection_count
        .store(0, std::sync::atomic::Ordering::Relaxed);
    let page = runtime
        .store
        .group_items_page(
            context.session_id,
            context.session_id,
            branch,
            context.turn_id,
            crate::ItemGroup { start, end },
            crate::ItemPosition::Latest,
        )
        .await
        .unwrap();
    assert_eq!(page.items.len(), 50);
    assert_eq!(
        runtime.active[&context.session_id]
            .temporary_parts
            .lock()
            .projection_count
            .load(std::sync::atomic::Ordering::Relaxed),
        50
    );
    assert!(page.items.iter().all(|item| matches!(&item.body, crate::ItemPreview::Reasoning { text, .. } if text.starts_with("reason "))));
    close(runtime).await;
}

#[tokio::test]
async fn history_preview_durable_confirmation_wins_sampled_tail_and_retirement() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let branch = runtime.active[&context.session_id].turn.branch_id;
    let part = Part::text("live tail");
    change(
        &mut runtime,
        context.turn_id,
        vec![PartChange::Put(Box::new(part.clone()))],
        Usage::default(),
    )
    .await;
    let sampled =
        crate::storage::capture_history_preview(&runtime.store.active_parts, context.session_id);
    let live = runtime
        .store
        .history_page(
            context.session_id,
            branch,
            crate::HistoryPosition::Latest,
            crate::HistoryLimit::default(),
        )
        .await
        .unwrap();
    assert!(live.items.iter().any(
        |item| item.id == item_id(&part) && item.durability == crate::ItemDurability::Temporary
    ));
    confirm(&mut runtime, context.turn_id, vec![part.clone()]).await;
    let mut page = runtime
        .store
        .history_page(
            context.session_id,
            branch,
            crate::HistoryPosition::Latest,
            crate::HistoryLimit::default(),
        )
        .await
        .unwrap();
    crate::storage::overlay_history_preview(&mut page, sampled, true);
    assert!(page.items.iter().any(
        |item| item.id == item_id(&part) && item.durability == crate::ItemDurability::Confirmed
    ));
    let task_id = runtime.active[&context.session_id].task_id;
    runtime
        .completed(Ok((
            task_id,
            engine::ExecutionOutcome {
                turn_id: context.turn_id,
                result: TurnResult::Cancelled,
                usage: Usage::default(),
            },
        )))
        .await
        .unwrap();
    let retired = runtime
        .store
        .history_page(
            context.session_id,
            branch,
            crate::HistoryPosition::Latest,
            crate::HistoryLimit::default(),
        )
        .await
        .unwrap();
    assert!(retired.items.iter().any(
        |item| item.id == item_id(&part) && item.durability == crate::ItemDurability::Confirmed
    ));
    close(runtime).await;
}

#[tokio::test]
async fn live_history_preview_stays_within_requested_branch() {
    let (_dir, mut runtime, context, child) = inbox_fixture().await;
    let part = Part::text("visible only on original branch");
    change(
        &mut runtime,
        context.turn_id,
        vec![PartChange::Put(Box::new(part.clone()))],
        Usage::default(),
    )
    .await;
    assert!(matches!(
        runtime
            .store
            .history_page(
                context.session_id,
                child.selected_branch_id,
                crate::HistoryPosition::Latest,
                crate::HistoryLimit::default()
            )
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    close(runtime).await;
}

#[tokio::test]
async fn direct_and_subscribed_metadata_share_live_usage_steps_and_stop_scope() {
    let (_dir, mut runtime, context, child) = inbox_fixture().await;
    let part = Part::text("live preview");
    change(
        &mut runtime,
        context.turn_id,
        vec![PartChange::Put(Box::new(part.clone()))],
        Usage {
            input_tokens: 7,
            output_tokens: 3,
            generation_ms: 5,
        },
    )
    .await;
    let scope = Scope::Session {
        session_id: context.session_id,
    };
    let direct = runtime
        .store
        .session_collaboration(context.session_id)
        .await
        .unwrap();
    let root = direct
        .iter()
        .find(|v| v.session.id == context.session_id)
        .unwrap();
    assert_eq!(root.active_turn_id, Some(context.turn_id));
    assert_eq!(root.usage.input_tokens, 7);
    assert_eq!(root.usage.output_tokens, 3);
    assert!(
        matches!(&root.current_step, Some(crate::StepPreview { body: crate::StepPreviewBody::Text { text }, .. }) if text == "live preview")
    );
    let (watcher, mut receiver, _) = Watcher::new();
    runtime.store.observers.lock().watchers.insert(10, watcher);
    runtime.store.subscribe(10, scope).await.unwrap();
    assert!(receiver.try_recv().is_err());
    let subscribed = runtime
        .store
        .session_collaboration(context.session_id)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&direct).unwrap(),
        serde_json::to_value(&subscribed).unwrap()
    );
    runtime.stop_scope(context.session_id).await.unwrap();
    let stopped = runtime
        .store
        .session_collaboration(context.session_id)
        .await
        .unwrap();
    for id in [context.session_id, child.id] {
        assert!(
            stopped
                .iter()
                .find(|v| v.session.id == id)
                .unwrap()
                .stopping
        );
    }
    close(runtime).await;
}
