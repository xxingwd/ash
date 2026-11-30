use super::*;
use crate::storage::{transactions::Confirmation, AgentCreation, StartPermission};
use ash_core::{
    InputMode, InvocationRef, MessageContent, MessageSource, Reference, TurnId, TurnState,
};

async fn fixture() -> (tempfile::TempDir, Store, Session, Session, Reference) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let parent = store_root(&store, dir.path()).await;
    let (_, execution) = stored_response(&store, parent, "source").await;
    let parent = store.session(parent).await.unwrap();
    let mut child = parent.clone();
    child.id = SessionId::new();
    child.parent_id = Some(parent.id);
    child.selected_branch_id = BranchId::new();
    child.name = "child".into();
    store.create_session(child.clone()).await.unwrap();
    let source = Reference::Invocation {
        target: InvocationRef {
            session_id: parent.id,
            turn_id: execution.id,
            tool_item_id: ItemId::new(),
        },
    };
    (dir, store, parent, child, source)
}

fn notification_id(execution: TurnId) -> ItemId {
    ItemId::from(uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_OID,
        format!("ash.agent_finished/{execution}").as_bytes(),
    ))
}

fn input_content(item: &Item) -> Input {
    let ItemBody::Message {
        content,
        submission: Some(_),
        ..
    } = &item.body
    else {
        panic!("expected an input Item")
    };
    Input {
        content: content
            .iter()
            .map(|value| match value {
                MessageContent::Text { text } => ash_core::Content::Text(text.clone()),
                MessageContent::Image {
                    media_type, data, ..
                } => ash_core::Content::Image {
                    media_type: media_type.clone(),
                    data: data.clone(),
                },
            })
            .collect(),
    }
}
fn original_branch(item: &Item) -> BranchId {
    let ItemBody::Message {
        submission: Some(submission),
        ..
    } = &item.body
    else {
        panic!("expected submission facts")
    };
    submission.original_branch_id
}
fn mode(item: &Item) -> InputMode {
    let ItemBody::Message {
        submission: Some(submission),
        ..
    } = &item.body
    else {
        panic!("expected submission facts")
    };
    submission.original_mode
}
async fn admit(store: &Store, branch: BranchId) -> (Arc<Item>, Turn) {
    store
        .claim_authorized(branch, StartPermission::Queued)
        .await
        .unwrap()
        .unwrap()
}
fn creation(source: Reference, spec: serde_json::Value, initial: (ItemId, Input)) -> AgentCreation {
    AgentCreation {
        source,
        spec,
        initial,
        request: None,
        operation: None,
        workspace: None,
    }
}

thread_local! {
    static COMPLETION_READS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[tokio::test]
async fn completion_reads_only_bounded_text_and_attachments_in_original_order() {
    use ash_core::{Content, ToolCallId, ToolOutput};
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    let (_dir, store, _, child, _) = fixture().await;
    store
        .send_mode(
            child.selected_branch_id,
            ItemId::new(),
            "work".into(),
            None,
            None,
            InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, execution) = admit(&store, child.selected_branch_id).await;
    let image = |size, byte| Content::Image {
        media_type: "image/png".into(),
        data: vec![byte; size].into(),
    };
    let tool = |attachments| {
        Part::new(ash_core::ItemBody::Tool {
            preview: Default::default(),
            name: "fixture".into(),
            call_id: ToolCallId::new(),
            progress: ToolProgress::Finished {
                input: serde_json::json!({"private": "parameters".repeat(100_000)}),
                result: Ok(ToolOutput::with_attachments(
                    "unneeded output".repeat(100_000),
                    attachments,
                )),
            },
        })
    };
    let text = format!("\0{}end", "界".repeat(64 * 1024));
    let direct = Part::new(Part::assistant_message(ash_core::MessageContent::Image {
        media_type: "image/png".into(),
        data: vec![1; 2].into(),
        alt: None,
    }));
    confirm_parts(
        &store,
        &execution,
        &[
            Part::text("earlier answer"),
            direct,
            tool(vec![
                Content::Text("first attachment".into()),
                image(3, 2),
                Content::Text("middle".into()),
                image(4, 3),
            ]),
            tool(vec![
                image(9 * 1024 * 1024, 4),
                Content::Text("after budget".into()),
            ]),
            Part::text(text.clone()),
        ],
        Usage::default(),
        true,
    )
    .await;
    store
        .call(|c| {
            COMPLETION_READS.with_borrow_mut(Vec::clear);
            c.trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(|event| {
                    if let TraceEvent::Stmt(statement, _) = event {
                        let sql = statement.sql();
                        if sql.trim_start().starts_with("SELECT")
                            || sql.trim_start().starts_with("WITH")
                        {
                            COMPLETION_READS.with_borrow_mut(|reads| {
                                reads.push(statement.expanded_sql().unwrap())
                            });
                        }
                    }
                }),
            );
            Ok(())
        })
        .await
        .unwrap();
    let (_, notice) = store
        .finish_execution(
            execution.id,
            TurnResult::Stopped(StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
    let reads = store
        .call(|c| {
            c.trace_v2(TraceEventCodes::empty(), None);
            Ok(COMPLETION_READS.take())
        })
        .await
        .unwrap();
    let content = input_content(&notice.unwrap()).content;
    assert_eq!(
        content[0],
        Content::Text(text.chars().take(64 * 1024).collect())
    );
    assert!(matches!(&content[1], Content::Text(text) if text.contains("shortened")));
    assert_eq!(
        &content[2..7],
        &[
            image(2, 1),
            Content::Text("first attachment".into()),
            image(3, 2),
            Content::Text("middle".into()),
            image(4, 3)
        ]
    );
    assert!(matches!(&content[7], Content::Text(text) if text.contains("Additional attachments")));
    assert_eq!(content.len(), 8);
    assert!(
        reads.iter().all(|sql| !sql.contains("SELECT i.*")
            && !sql.contains("SELECT p.*")
            && !sql.contains("input_payload")
            && !sql.contains("provider")),
        "{reads:?}"
    );
    assert_eq!(
        reads
            .iter()
            .filter(|sql| sql.starts_with("SELECT data FROM item_images"))
            .count(),
        3
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn one_execution_receives_multiple_inputs_and_routes_one_injected_completion() {
    let (_dir, store, parent, child, source) = fixture().await;
    let first = ItemId::new();
    store
        .send_mode(
            child.selected_branch_id,
            first,
            "first".into(),
            Some(source.clone()),
            None,
            InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, execution) = admit(&store, child.selected_branch_id).await;
    let second = ItemId::new();
    store
        .send_mode(
            child.selected_branch_id,
            second,
            "followup".into(),
            Some(source),
            None,
            InputMode::Steer,
        )
        .await
        .unwrap();
    let output = Item {
        id: ItemId::new(),
        session_id: child.id,
        turn_id: execution.id,
        position: 2,
        body: ItemBody::Message {
            source: MessageSource::Assistant,
            content: vec![MessageContent::Text {
                text: "final".into(),
            }],
            submission: None,
            reply_to: None,
        },
        provider: None,
    };
    store
        .confirm(
            execution.id,
            Confirmation {
                expected_next_position: 1,
                items: vec![output],
                consume: vec![second],
                accept_initial: true,
                usage: Usage::default(),
            },
            Default::default(),
        )
        .await
        .unwrap();
    store
        .finish_execution(
            execution.id,
            TurnResult::Stopped(StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
    let notification = store.item(notification_id(execution.id)).await.unwrap();
    assert_eq!(mode(&notification), InputMode::Inject);
    assert!(input_content(&notification).text().contains("final"));
    assert!(
        matches!(&notification.body, ItemBody::Message { source: MessageSource::AgentFinished { execution: reference, .. }, .. } if reference.session_id == child.id && reference.turn_id == execution.id)
    );
    assert_eq!(
        store.inbox(parent.selected_branch_id).await.unwrap().len(),
        1
    );
    let consumed = store.item(second).await.unwrap();
    assert_eq!(consumed.turn_id, execution.id);
    assert_eq!(consumed.position, 1);
    assert!(
        matches!(store.turn(execution.id).await.unwrap().state, TurnState::Finished { consumed_through: Some(id), .. } if id == second)
    );
    assert!(store
        .claim_authorized(parent.selected_branch_id, StartPermission::Queued)
        .await
        .unwrap()
        .is_none());
    store.close().await.unwrap();
}

#[tokio::test]
async fn finalization_and_result_enqueue_roll_back_together() {
    let (_dir, store, _parent, child, source) = fixture().await;
    store
        .send_mode(
            child.selected_branch_id,
            ItemId::new(),
            "work".into(),
            Some(source),
            None,
            InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, execution) = admit(&store, child.selected_branch_id).await;
    let notification = notification_id(execution.id);
    store.call(move |c| c.execute_batch(&format!("CREATE TRIGGER reject_result BEFORE INSERT ON items WHEN NEW.id='{notification}' BEGIN SELECT RAISE(ABORT,'result failure'); END;")).map_err(|e| AshError::Storage(e.into()))).await.unwrap();
    assert!(matches!(store
        .finish_execution(execution.id, TurnResult::Cancelled, Usage::default())
        .await,
        Err(AshError::Storage(error)) if error.to_string().contains("result failure")
    ));
    assert!(matches!(
        store.turn(execution.id).await.unwrap().state,
        TurnState::Running { .. }
    ));
    store
        .call(|c| {
            c.execute_batch("DROP TRIGGER reject_result")
                .map_err(|e| AshError::Storage(e.into()))
        })
        .await
        .unwrap();
    store
        .finish_execution(execution.id, TurnResult::Cancelled, Usage::default())
        .await
        .unwrap();
    let notice = store.item(notification).await.unwrap();
    assert_eq!(mode(&notice), InputMode::Inject);
    assert!(input_content(&notice).is_empty());
    assert!(matches!(
        &notice.body,
        ItemBody::Message {
            source: MessageSource::AgentFinished {
                result: TurnResult::Cancelled,
                ..
            },
            ..
        }
    ));
    store.close().await.unwrap();
}

#[tokio::test]
async fn injected_input_cannot_start_work_but_does_not_block_a_later_followup() {
    let (_dir, store, parent, _, source) = fixture().await;
    let injected = ItemId::new();
    store
        .send_mode(
            parent.selected_branch_id,
            injected,
            "report".into(),
            Some(source),
            None,
            InputMode::Inject,
        )
        .await
        .unwrap();
    assert!(store
        .claim_authorized(parent.selected_branch_id, StartPermission::Queued)
        .await
        .unwrap()
        .is_none());
    let followup = ItemId::new();
    store
        .send_mode(
            parent.selected_branch_id,
            followup,
            "new work".into(),
            None,
            None,
            InputMode::Followup,
        )
        .await
        .unwrap();
    let (anchor, _) = admit(&store, parent.selected_branch_id).await;
    assert_eq!(anchor.id, followup);
    let item = store.item(injected).await.unwrap();
    assert!(
        matches!(store.turn(item.turn_id).await.unwrap().state, TurnState::Pending { first_item } if first_item == injected)
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn rejected_receipt_keeps_input_pending_and_usage_unchanged() {
    let (_dir, store, _, child, source) = fixture().await;
    store
        .send_mode(
            child.selected_branch_id,
            ItemId::new(),
            "work".into(),
            Some(source.clone()),
            None,
            InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, execution) = admit(&store, child.selected_branch_id).await;
    let input = ItemId::new();
    store
        .send_mode(
            child.selected_branch_id,
            input,
            "later".into(),
            Some(source),
            None,
            InputMode::Steer,
        )
        .await
        .unwrap();
    assert!(store
        .confirm(
            execution.id,
            Confirmation {
                expected_next_position: 1,
                items: vec![],
                consume: vec![input, input],
                accept_initial: true,
                usage: Usage {
                    input_tokens: 12,
                    ..Default::default()
                },
            },
            Default::default()
        )
        .await
        .is_err());
    let item = store.item(input).await.unwrap();
    assert!(
        matches!(store.turn(item.turn_id).await.unwrap().state, TurnState::Pending { first_item } if first_item == input)
    );
    assert!(
        matches!(store.turn(execution.id).await.unwrap().state, TurnState::Running { usage, consumed_through: None, .. } if usage == Usage::default())
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn agent_creation_retries_keep_the_same_child_and_initial_input() {
    let (_dir, store, parent, mut child, source) = fixture().await;
    child.id = SessionId::new();
    child.selected_branch_id = BranchId::new();
    child.name = "协作模块开发".into();
    let input_id = ItemId::new();
    let spec = serde_json::json!({"name":"协作模块开发", "message":"task", "profile":"review"});
    let initial = (input_id, Input::user("task"));
    let Reference::Invocation { target: invocation } = source.clone() else {
        panic!("expected invocation source")
    };
    assert!(!store
        .tool_creation_exists(invocation.clone())
        .await
        .unwrap());
    let (created_child, first, created) = store
        .create_agent_operation(
            child.clone(),
            creation(source.clone(), spec.clone(), initial.clone()),
        )
        .await
        .unwrap();
    assert!(created);
    assert!(store
        .tool_creation_exists(invocation.clone())
        .await
        .unwrap());
    assert_ne!(
        created_child.id.to_string(),
        invocation.tool_item_id.to_string()
    );
    let mut unrelated = invocation;
    unrelated.turn_id = TurnId::new();
    assert!(!store.tool_creation_exists(unrelated).await.unwrap());
    assert_eq!(created_child.name, "协作模块开发");
    assert_eq!(mode(&first), InputMode::Followup);
    let (retried_child, retry, created) = store
        .create_agent_operation(child.clone(), creation(source.clone(), spec, initial))
        .await
        .unwrap();
    assert!(!created);
    assert_eq!(retried_child.name, created_child.name);
    assert_eq!(retry.id, first.id);
    assert_eq!(
        store.inbox(child.selected_branch_id).await.unwrap().len(),
        1
    );
    let mut renamed_child = child.clone();
    renamed_child.name = "独立审查".into();
    assert!(matches!(
        store
            .create_agent_operation(
                renamed_child,
                creation(
                    source.clone(),
                    serde_json::json!({"name":"独立审查", "message":"task", "profile":"review"}),
                    (input_id, "task".into())
                )
            )
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        store
            .create_agent_operation(
                child,
                creation(
                    source,
                    serde_json::json!({"name":"协作模块开发", "message":"changed"}),
                    (input_id, "changed".into())
                )
            )
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert_eq!(
        store
            .sessions(None, Some(parent.root_id))
            .await
            .unwrap()
            .len(),
        3
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn rejected_initial_input_rolls_back_agent_creation() {
    let (_dir, store, parent, mut child, source) = fixture().await;
    child.id = SessionId::new();
    child.selected_branch_id = BranchId::new();
    let child_id = child.id;
    let input = ItemId::new();
    store.call(move |c| c.execute_batch(&format!("CREATE TRIGGER reject_initial BEFORE INSERT ON items WHEN NEW.id='{input}' BEGIN SELECT RAISE(ABORT,'initial failure'); END;")).map_err(|e| AshError::Storage(e.into()))).await.unwrap();
    assert!(store
        .create_agent_operation(
            child,
            creation(
                source,
                serde_json::json!({"message":"task"}),
                (input, "task".into())
            )
        )
        .await
        .is_err());
    assert!(matches!(
        store.session(child_id).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert_eq!(
        store
            .sessions(None, Some(parent.root_id))
            .await
            .unwrap()
            .len(),
        2
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn completion_uses_the_parent_branch_selected_at_commit_and_never_moves_later() {
    let (_dir, store, parent, child, source) = fixture().await;
    store
        .send_mode(
            child.selected_branch_id,
            ItemId::new(),
            "task".into(),
            Some(source),
            None,
            InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, execution) = admit(&store, child.selected_branch_id).await;
    let branch = BranchId::new();
    store
        .fork(
            parent.id,
            branch,
            None,
            store.session(parent.id).await.unwrap().revision,
        )
        .await
        .unwrap();
    store
        .finish_execution(
            execution.id,
            TurnResult::Stopped(StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
    let notice = store.item(notification_id(execution.id)).await.unwrap();
    assert!(input_content(&notice).is_empty());
    assert_eq!(original_branch(&notice), branch);
    store
        .select_branch(
            parent.id,
            parent.selected_branch_id,
            store.session(parent.id).await.unwrap().revision,
        )
        .await
        .unwrap();
    assert_eq!(
        original_branch(&store.item(notice.id).await.unwrap()),
        branch
    );
    assert!(store
        .inbox(parent.selected_branch_id)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(store.inbox(branch).await.unwrap().len(), 1);
    store.close().await.unwrap();
}
