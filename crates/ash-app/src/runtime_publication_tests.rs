//! Publication ownership characterization. Explicit flush calls exercise the same
//! handler as the timer; these tests do not pretend to run Runtime's select loop.
use super::step_tests::inbox_fixture;
use super::*;
use ash_agent::engine::PartChange;

async fn observe(runtime: &mut Runtime, id: u64, session: SessionId) -> mpsc::Receiver<Observed> {
    let (watcher, mut receiver, _) = Watcher::new();
    runtime.watchers.insert(id, watcher);
    runtime
        .subscribe(
            id,
            1,
            Scope::Session {
                session_id: session,
            },
            crate::HistoryLimit::default(),
        )
        .await
        .unwrap();
    assert!(matches!(
        receiver.recv().await,
        Some(Observed::Snapshot { .. })
    ));
    receiver
}
fn updates(receiver: &mut mpsc::Receiver<Observed>) -> Vec<Change> {
    let mut updates = vec![];
    while let Ok(event) = receiver.try_recv() {
        if let Observed::Change { change, .. } = event {
            if matches!(
                change.as_ref(),
                Change::ItemUpdate { .. } | Change::TurnUpdate { .. } | Change::ItemsRemoved { .. }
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
fn turn_id(message: MessageId) -> ash_core::TurnId {
    ash_core::TurnId::from(uuid::Uuid::from(message))
}
async fn change(runtime: &mut Runtime, message: MessageId, changes: Vec<PartChange>, usage: Usage) {
    runtime
        .engine_event(EngineEvent::Change {
            message_id: message,
            changes,
            usage,
        })
        .await
        .unwrap();
}
async fn confirm(runtime: &mut Runtime, message: MessageId, parts: Vec<Part>) {
    runtime
        .engine_event(EngineEvent::Stage {
            message_id: message,
            parts: parts.clone().into(),
        })
        .await
        .unwrap();
    let (reply, result) = oneshot::channel();
    runtime
        .commit(CommitRequest {
            message_id: message,
            part_ids: parts.iter().map(|part| part.id).collect(),
            usage: Usage::default(),
            reply,
        })
        .await
        .unwrap();
    result.await.unwrap().unwrap();
}
async fn close(mut runtime: Runtime) {
    runtime.tasks.abort_all();
    while runtime.tasks.join_next().await.is_some() {}
    runtime.store.close().await.unwrap();
}

#[tokio::test]
async fn reconnect_flushes_old_tail_before_snapshot_and_confirmation_never_repeats_operations() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let mut old = observe(&mut runtime, 1, context.session_id).await;
    let confirmed = Part::text("confirmed prefix");
    confirm(&mut runtime, context.message_id, vec![confirmed.clone()]).await;
    updates(&mut old);
    let temporary = Part::text("temporary");
    change(
        &mut runtime,
        context.message_id,
        vec![PartChange::Put(Box::new(temporary.clone()))],
        Usage::default(),
    )
    .await;
    let (watcher, mut fresh, _) = Watcher::new();
    runtime.watchers.insert(2, watcher);
    runtime
        .subscribe(
            2,
            1,
            Scope::Session {
                session_id: context.session_id,
            },
            crate::HistoryLimit::default(),
        )
        .await
        .unwrap();
    let published = updates(&mut old);
    assert!(published.iter().any(|change| matches!(change, Change::ItemUpdate { update } if update.item.id == item_id(&temporary) && update.item.durability == crate::ItemDurability::Temporary)));
    let Some(Observed::Snapshot { snapshot, .. }) = fresh.try_recv().ok() else {
        panic!("expected fresh baseline after old tail flush");
    };
    assert!(snapshot
        .items
        .iter()
        .any(|item| item.id == item_id(&temporary)
            && item.durability == crate::ItemDurability::Temporary));
    runtime
        .read(
            2,
            1,
            "confirmed-prefix".into(),
            crate::ReadRequest::Items {
                session_id: context.session_id,
                turn_id: turn_id(context.message_id),
                position: crate::ItemPosition::Latest,
            },
        )
        .await
        .unwrap();
    let Some(Observed::Page {
        page: crate::ReadPage::Items { page },
        ..
    }) = fresh.try_recv().ok()
    else {
        panic!("expected item baseline");
    };
    assert!(page.items.iter().any(|item| item.id == item_id(&confirmed)
        && item.durability == crate::ItemDurability::Confirmed));
    assert!(runtime.next_message_update.is_none());
    let mut temporary = temporary;
    if let PartBody::Text { text } = &mut temporary.body {
        text.push_str(" appended");
    }
    change(
        &mut runtime,
        context.message_id,
        vec![PartChange::Append {
            part_id: temporary.id,
            text: " appended".into(),
        }],
        Usage::default(),
    )
    .await;
    confirm(&mut runtime, context.message_id, vec![temporary.clone()]).await;
    for receiver in [&mut old, &mut fresh] {
        let published = updates(receiver);
        let relevant: Vec<_> = published
            .iter()
            .filter_map(|change| match change {
                Change::ItemUpdate { update } if update.item.id == item_id(&temporary) => {
                    Some(&update.item)
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            relevant.len(),
            2,
            "pending append must publish before confirmation"
        );
        assert!(
            matches!(&relevant[0].body, crate::ItemPreview::Message { content, .. } if matches!(content.as_slice(), [crate::MessageContentView::Text { text, .. }] if text == "temporary appended"))
        );
        assert_eq!(relevant[0].durability, crate::ItemDurability::Temporary);
        assert_eq!(relevant[1].durability, crate::ItemDurability::Confirmed);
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
        context.message_id,
        vec![PartChange::Put(Box::new(part.clone()))],
        Usage::default(),
    )
    .await;
    let task_id = runtime.active[&context.session_id].task_id;
    runtime
        .completed(Ok((
            task_id,
            engine::ExecutionOutcome {
                message_id: context.message_id,
                result: MessageResult::Cancelled,
                usage: Usage::default(),
            },
        )))
        .await
        .unwrap();
    let published = updates(&mut receiver);
    let inserted = published.iter().position(|change| matches!(change, Change::ItemUpdate { update } if update.item.id == item_id(&part) && update.item.durability == crate::ItemDurability::Temporary)).unwrap();
    let removed = published.iter().position(|change| matches!(change, Change::ItemsRemoved { item_ids, .. } if item_ids.contains(&item_id(&part)))).unwrap();
    let finished = published.iter().position(|change| matches!(change, Change::TurnUpdate { update } if matches!(&update.state, Some(ash_core::TurnState::Finished { result: ash_core::TurnResult::Cancelled, .. })))).unwrap();
    assert!(inserted < removed && removed < finished);
    assert!(!runtime.active.contains_key(&context.session_id));
    assert!(runtime.next_message_update.is_none());
    runtime.schedule_update();
    runtime.flush_messages();
    assert!(updates(&mut receiver).is_empty());
    assert!(runtime.next_message_update.is_none());
    assert!(!runtime
        .store
        .items(turn_id(context.message_id))
        .await
        .unwrap()
        .iter()
        .any(|item| item.id == item_id(&part)));
    close(runtime).await;
}

#[tokio::test]
async fn old_execution_events_do_not_change_current_publication_in_the_same_session() {
    let (_dir, mut runtime, mut context, _) = inbox_fixture().await;
    let stale = context.message_id;
    let mut active = runtime.active.remove(&context.session_id).unwrap();
    runtime
        .store
        .finish_execution(
            turn_id(stale),
            ash_core::TurnResult::Cancelled,
            Usage::default(),
        )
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
    context.message_id = MessageId::from(uuid::Uuid::from(turn.id));
    active.turn = turn;
    active.confirmed = vec![first.as_ref().clone()];
    active.temporary_parts = Default::default();
    active.temporary_parts.start_position = 1;
    // The fixture task is inert; reuse its slot for the next real Store claim.
    runtime.active.insert(context.session_id, active);
    let mut receiver = observe(&mut runtime, 1, context.session_id).await;
    let current = Part::text("current execution");
    change(
        &mut runtime,
        context.message_id,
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
            message_id: stale,
            part: Box::new(Part::text("obsolete tool")),
        })
        .await
        .unwrap();
    assert!(matches!(
        runtime
            .engine_event(EngineEvent::Stage {
                message_id: stale,
                parts: vec![Part::text("obsolete stage")].into()
            })
            .await,
        Ok(())
    ));
    runtime.flush_messages();
    assert!(updates(&mut receiver).is_empty());
    let active = &runtime.active[&context.session_id];
    assert_eq!(active.temporary_parts.parts, vec![current]);
    assert_eq!(active.live_usage, Usage::default());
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
        context.message_id,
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
        context.message_id,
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
        matches!(published.as_slice(), [Change::TurnUpdate { update }] if matches!(&update.state, Some(ash_core::TurnState::Running { usage, .. }) if usage.input_tokens == 2))
    );
    assert!(runtime.active[&context.session_id]
        .temporary_parts
        .parts
        .is_empty());
    runtime.schedule_update();
    runtime.flush_messages();
    assert!(updates(&mut receiver).is_empty());
    assert!(runtime.next_message_update.is_none());
    close(runtime).await;
}

#[tokio::test]
async fn timeline_lease_streams_direct_items_but_not_folded_tokens() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let mut receiver = observe(&mut runtime, 1, context.session_id).await;
    let reasoning = Part::new(PartBody::Reasoning {
        text: "thinking".into(),
        elapsed_seconds: 0,
    });
    let answer = Part::text("answer");
    change(
        &mut runtime,
        context.message_id,
        vec![
            PartChange::Put(Box::new(reasoning.clone())),
            PartChange::Put(Box::new(answer.clone())),
        ],
        Usage::default(),
    )
    .await;
    runtime.flush_messages();
    while receiver.try_recv().is_ok() {}
    runtime
        .read(
            1,
            1,
            "timeline".into(),
            crate::ReadRequest::Timeline {
                session_id: context.session_id,
                turn_id: turn_id(context.message_id),
                position: crate::ItemPosition::Latest,
            },
        )
        .await
        .unwrap();
    let Some(Observed::Page {
        page: crate::ReadPage::Timeline { page },
        ..
    }) = receiver.recv().await
    else {
        panic!("missing timeline")
    };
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
    runtime
        .read(
            1,
            1,
            "group".into(),
            crate::ReadRequest::GroupItems {
                session_id: context.session_id,
                turn_id: turn_id(context.message_id),
                group: crate::ItemGroup {
                    start: group_start,
                    end: group_end,
                },
                position: crate::ItemPosition::Latest,
            },
        )
        .await
        .unwrap();
    let Some(Observed::Page {
        page: crate::ReadPage::Items { page: members },
        ..
    }) = receiver.recv().await
    else {
        panic!("missing group page")
    };
    assert!(members
        .items
        .iter()
        .any(|item| item.id == item_id(&reasoning)));
    assert_eq!(
        (members.range.start, members.range.end),
        (group_start.position, group_end.position + 1)
    );
    let (reply, released) = oneshot::channel();
    runtime
        .handle(Command::ReleaseRange {
            observer: 1,
            registration: 1,
            range_id: members.range.range_id,
            reply,
        })
        .await
        .unwrap();
    released.await.unwrap().unwrap();
    assert!(page
        .rows
        .iter()
        .any(|row| matches!(row,crate::TimelineRow::Item {item} if item.id==item_id(&answer))));
    change(
        &mut runtime,
        context.message_id,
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
    while let Ok(event) = receiver.try_recv() {
        if let Observed::Change { change, .. } = event {
            match change.as_ref() {
                Change::TimelineChanged { .. } => {
                    panic!("ordinary tokens must not invalidate timeline")
                }
                Change::ItemUpdate { update } if update.item.id == item_id(&reasoning) => {
                    panic!("folded item was delivered")
                }
                Change::ItemUpdate { update } if update.item.id == item_id(&answer) => {
                    direct = true
                }
                _ => {}
            }
        }
    }
    assert!(direct);
    change(
        &mut runtime,
        context.message_id,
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
    finished_reasoning.body = PartBody::Reasoning {
        text: "thinking more".into(),
        elapsed_seconds: 1,
    };
    let mut finished_answer = answer;
    finished_answer.body = PartBody::Text {
        text: "answer more".into(),
    };
    confirm(
        &mut runtime,
        context.message_id,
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
    let mut receiver = observe(&mut runtime, 1, context.session_id).await;
    let answer = Part::text("middle answer");
    let reasoning = Part::new(PartBody::Reasoning {
        text: "later step".into(),
        elapsed_seconds: 0,
    });
    change(
        &mut runtime,
        context.message_id,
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
    runtime
        .read(
            1,
            1,
            "history-1".into(),
            crate::ReadRequest::History {
                branch_id: branch,
                position: crate::HistoryPosition::Latest,
                limit: crate::HistoryLimit::default(),
            },
        )
        .await
        .unwrap();
    let mut found = None;
    while let Ok(event) = receiver.try_recv() {
        if let Observed::Page {
            page: crate::ReadPage::History { page },
            ..
        } = event
        {
            found = Some(page);
        }
    }
    let page = found.expect("history page");
    assert!(!page.items.iter().any(|item| item.id == item_id(&answer)));
    let blank = Part::text("   ");
    change(
        &mut runtime,
        context.message_id,
        vec![PartChange::Put(Box::new(blank.clone()))],
        Usage::default(),
    )
    .await;
    runtime
        .read(
            1,
            1,
            "history-2".into(),
            crate::ReadRequest::History {
                branch_id: branch,
                position: crate::HistoryPosition::Latest,
                limit: crate::HistoryLimit::default(),
            },
        )
        .await
        .unwrap();
    let mut found = None;
    while let Ok(event) = receiver.try_recv() {
        if let Observed::Page {
            page: crate::ReadPage::History { page },
            ..
        } = event
        {
            found = Some(page);
        }
    }
    let page = found.expect("history page");
    assert!(page.items.iter().any(|item| item.id == item_id(&blank)));
    assert!(!page.items.iter().any(|item| item.id == item_id(&answer)));
    let image = Part::new(PartBody::Image {
        media_type: "image/png".into(),
        data: vec![1, 2, 3].into(),
        alt: None,
    });
    change(
        &mut runtime,
        context.message_id,
        vec![PartChange::Put(Box::new(image.clone()))],
        Usage::default(),
    )
    .await;
    runtime
        .read(
            1,
            1,
            "history-3".into(),
            crate::ReadRequest::History {
                branch_id: branch,
                position: crate::HistoryPosition::Latest,
                limit: crate::HistoryLimit::default(),
            },
        )
        .await
        .unwrap();
    let mut found = None;
    while let Ok(event) = receiver.try_recv() {
        if let Observed::Page {
            page: crate::ReadPage::History { page },
            ..
        } = event
        {
            found = Some(page);
        }
    }
    let page = found.expect("history page");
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
        context.message_id,
        vec![PartChange::Put(Box::new(part.clone()))],
        Usage::default(),
    )
    .await;
    runtime.flush_messages();
    assert!(!updates(&mut receiver)
        .iter()
        .any(|c| matches!(c,Change::TurnUpdate {update} if update.has_output.is_some())));
    change(
        &mut runtime,
        context.message_id,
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
        .any(|c| matches!(c,Change::TurnUpdate {update} if update.has_output==Some(true))));
    change(
        &mut runtime,
        context.message_id,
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
        .any(|c| matches!(c,Change::TurnUpdate {update} if update.has_output.is_some())));
    change(
        &mut runtime,
        context.message_id,
        vec![PartChange::Clear],
        Usage::default(),
    )
    .await;
    runtime.flush_messages();
    assert!(updates(&mut receiver)
        .iter()
        .any(|c| matches!(c,Change::TurnUpdate {update} if update.has_output==Some(false))));
    close(runtime).await;
}

#[tokio::test]
async fn turn_stats_follow_confirmed_tools_without_loading_the_directory() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let mut receiver = observe(&mut runtime, 1, context.session_id).await;
    let message = context.message_id;
    let turn = turn_id(message);
    let edit = |path: &str| {
        Part::new(PartBody::Tool {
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
        assert!(!updates(&mut receiver)
            .iter()
            .any(|c| matches!(c, Change::TurnUpdate { update } if update.stats.is_some())));
        confirm(&mut runtime, message, vec![part]).await;
        assert!(updates(&mut receiver).iter().any(
            |c| matches!(c, Change::TurnUpdate { update } if update.stats == Some(stats(count)))
        ));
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
                message_id: message,
                result: MessageResult::Cancelled,
                usage: Usage::default(),
            },
        )))
        .await
        .unwrap();
    let changes = updates(&mut receiver);
    assert!(changes.iter().any(|c| matches!(c, Change::ItemsRemoved { item_ids, .. } if item_ids.contains(&item_id(&staged)))));
    assert!(changes.iter().any(|c| matches!(c, Change::TurnUpdate { update } if update.stats == Some(stats(2)) && matches!(&update.state, Some(ash_core::TurnState::Finished { .. })))));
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
async fn timeline_and_group_project_only_selected_temporary_rows() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let mut receiver = observe(&mut runtime, 1, context.session_id).await;
    let mut parts = (0..120)
        .map(|i| {
            Part::new(PartBody::Reasoning {
                text: format!("reason {i}"),
                elapsed_seconds: 0,
            })
        })
        .collect::<Vec<_>>();
    parts.extend((0..120).map(|i| Part::text(format!("answer {i}"))));
    change(
        &mut runtime,
        context.message_id,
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
        .projection_count
        .store(0, std::sync::atomic::Ordering::Relaxed);
    runtime
        .read(
            1,
            1,
            "latest".into(),
            crate::ReadRequest::Timeline {
                session_id: context.session_id,
                turn_id: turn_id(context.message_id),
                position: crate::ItemPosition::Latest,
            },
        )
        .await
        .unwrap();
    let Some(Observed::Page {
        page: crate::ReadPage::Timeline { page },
        ..
    }) = receiver.recv().await
    else {
        panic!("timeline")
    };
    assert_eq!(page.rows.len(), 50);
    assert_eq!(
        runtime.active[&context.session_id]
            .temporary_parts
            .projection_count
            .load(std::sync::atomic::Ordering::Relaxed),
        50
    );
    let cursor = crate::ItemCursor {
        turn_id: turn_id(context.message_id),
        item_id: item_id(&parts[0]),
        position: 1,
    };
    runtime.active[&context.session_id]
        .temporary_parts
        .projection_count
        .store(0, std::sync::atomic::Ordering::Relaxed);
    runtime
        .read(
            1,
            1,
            "group-row".into(),
            crate::ReadRequest::Timeline {
                session_id: context.session_id,
                turn_id: turn_id(context.message_id),
                position: crate::ItemPosition::Anchor { cursor },
            },
        )
        .await
        .unwrap();
    let Some(Observed::Page {
        page: crate::ReadPage::Timeline { page },
        ..
    }) = receiver.recv().await
    else {
        panic!("group timeline")
    };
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
        .projection_count
        .store(0, std::sync::atomic::Ordering::Relaxed);
    runtime
        .read(
            1,
            1,
            "members".into(),
            crate::ReadRequest::GroupItems {
                session_id: context.session_id,
                turn_id: turn_id(context.message_id),
                group: crate::ItemGroup { start, end },
                position: crate::ItemPosition::Latest,
            },
        )
        .await
        .unwrap();
    let Some(Observed::Page {
        page: crate::ReadPage::Items { page },
        ..
    }) = receiver.recv().await
    else {
        panic!("members")
    };
    assert_eq!(page.items.len(), 50);
    assert_eq!(
        runtime.active[&context.session_id]
            .temporary_parts
            .projection_count
            .load(std::sync::atomic::Ordering::Relaxed),
        50
    );
    assert!(page.items.iter().all(|item| matches!(&item.body, crate::ItemPreview::Reasoning { text, .. } if text.starts_with("reason "))));
    close(runtime).await;
}

#[tokio::test]
async fn flat_items_project_only_selected_previews_and_keep_following_the_live_tail() {
    let (_dir, mut runtime, context, _) = inbox_fixture().await;
    let mut receiver = observe(&mut runtime, 1, context.session_id).await;
    let long = "🙂".repeat(crate::MESSAGE_TEXT_BYTES / '🙂'.len_utf8());
    let blank = Part::new(PartBody::Reasoning {
        text: " \u{3000}".into(),
        elapsed_seconds: 0,
    });
    let parts = (0..64)
        .map(|_| Part::text(long.clone()))
        .chain([blank.clone()])
        .map(|part| PartChange::Put(Box::new(part)))
        .collect();
    change(&mut runtime, context.message_id, parts, Usage::default()).await;
    runtime.flush_messages();
    while receiver.try_recv().is_ok() {}
    runtime.active[&context.session_id]
        .temporary_parts
        .projection_count
        .store(0, std::sync::atomic::Ordering::Relaxed);
    let turn_id = turn_id(context.message_id);
    runtime
        .read(
            1,
            1,
            "flat".into(),
            crate::ReadRequest::Items {
                session_id: context.session_id,
                turn_id,
                position: crate::ItemPosition::Latest,
            },
        )
        .await
        .unwrap();
    let Some(Observed::Page {
        page: crate::ReadPage::Items { page },
        ..
    }) = receiver.recv().await
    else {
        panic!("missing flat page")
    };
    assert_eq!(page.items.len(), crate::ITEM_LIMIT);
    assert_eq!(
        runtime.active[&context.session_id]
            .temporary_parts
            .projection_count
            .load(std::sync::atomic::Ordering::Relaxed),
        crate::ITEM_LIMIT
    );
    assert_eq!(page.items.last().unwrap().id, item_id(&blank));
    assert!(page.range.before.is_some());
    assert!(page.range.after.is_none());
    let mut total = 0;
    for item in &page.items[..page.items.len() - 1] {
        let crate::ItemPreview::Message {
            content,
            has_detail: true,
            ..
        } = &item.body
        else {
            panic!("expected truncated message preview")
        };
        let [crate::MessageContentView::Text {
            text,
            truncated: true,
        }] = content.as_slice()
        else {
            panic!("expected truncated text")
        };
        assert!(long.starts_with(text));
        total += text.len();
    }
    assert!(total <= crate::PAGE_BYTES);

    // The flat tail lease must deliver an appended non-message Item; a history
    // lease cannot deliver this, and a group lease cannot extend past its end.
    let appended = Part::new(PartBody::Reasoning {
        text: "appended".into(),
        elapsed_seconds: 0,
    });
    change(
        &mut runtime,
        context.message_id,
        vec![PartChange::Put(Box::new(appended.clone()))],
        Usage::default(),
    )
    .await;
    runtime.flush_messages();
    assert!(updates(&mut receiver).iter().any(|change| {
        matches!(change, Change::ItemUpdate { update } if update.item.id == item_id(&appended))
    }));
    close(runtime).await;
}
