use super::*;
use ash_core::{InputMode, MessageRef, PartId};

async fn fixture() -> (tempfile::TempDir, Store, Session, Session, MessageRef) {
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
    (
        dir,
        store,
        parent,
        child,
        execution.reference(Some(PartId::new())),
    )
}

fn notification_id(execution: MessageId) -> MessageId {
    MessageId::from(uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_OID,
        format!("ash.agent_finished/{execution}").as_bytes(),
    ))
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
        .send(
            child.selected_branch_id,
            MessageId::new(),
            "work".into(),
            None,
            None,
        )
        .await
        .unwrap();
    let (_, execution) = store
        .claim(child.selected_branch_id)
        .await
        .unwrap()
        .unwrap();
    let image = |size, byte| Content::Image {
        media_type: "image/png".into(),
        data: vec![byte; size].into(),
    };
    let tool = |attachments| {
        Part::new(PartBody::Tool {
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
    let direct = Part::new(PartBody::Image {
        media_type: "image/png".into(),
        data: vec![1; 2].into(),
        alt: None,
    });
    store
        .confirm(
            execution.id,
            vec![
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
            vec![],
        )
        .await
        .unwrap();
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
            MessageResult::Stopped(StopReason::EndTurn),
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
    let content = notice.unwrap().input_content().content;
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
        reads.iter().all(|sql| !sql.contains("SELECT p.*")
            && !sql.contains("input_payload")
            && !sql.contains("provider")),
        "{reads:?}"
    );
    assert_eq!(
        reads
            .iter()
            .filter(|sql| sql.starts_with("SELECT data FROM part_images"))
            .count(),
        3
    );
}

#[tokio::test]
async fn one_execution_receives_multiple_inputs_and_routes_one_injected_completion() {
    let (_dir, store, parent, child, source) = fixture().await;
    let first = MessageId::new();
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
    let (_, execution) = store
        .claim_authorized(
            child.selected_branch_id,
            crate::storage::StartPermission::Queued,
        )
        .await
        .unwrap()
        .unwrap();
    let second = MessageId::new();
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
    let received = Part::new(PartBody::Received {
        input_ids: vec![second],
    });
    store
        .confirm(
            execution.id,
            vec![received.clone(), Part::text("final")],
            Usage::default(),
            vec![(second, received.id)],
        )
        .await
        .unwrap();
    store
        .finish(
            execution.id,
            MessageResult::Stopped(StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
    let notification = store.message(notification_id(execution.id)).await.unwrap();
    assert_eq!(notification.input_mode(), Some(InputMode::Inject));
    assert!(notification.input_content().text().contains("final"));
    assert_eq!(notification.source(), Some(&execution.reference(None)));
    assert_eq!(
        store
            .pending(parent.selected_branch_id)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store.message(second).await.unwrap().delivery(),
        Some(&Delivery::Consumed {
            by: execution.part_reference(received.id)
        })
    );
    assert!(store
        .claim_authorized(
            parent.selected_branch_id,
            crate::storage::StartPermission::Queued
        )
        .await
        .unwrap()
        .is_none());
    store.close().await.unwrap();
}

#[tokio::test]
async fn finalization_and_result_enqueue_roll_back_together() {
    let (_dir, store, _parent, child, source) = fixture().await;
    store
        .send(
            child.selected_branch_id,
            MessageId::new(),
            "work".into(),
            Some(source),
            None,
        )
        .await
        .unwrap();
    let (_, execution) = store
        .claim(child.selected_branch_id)
        .await
        .unwrap()
        .unwrap();
    let notification = notification_id(execution.id);
    store.call(move |c| c.execute_batch(&format!("CREATE TRIGGER reject_result BEFORE INSERT ON messages WHEN NEW.id='{notification}' BEGIN SELECT RAISE(ABORT,'result failure'); END;")).map_err(|e| AshError::Storage(e.into()))).await.unwrap();
    assert!(store
        .finish(execution.id, MessageResult::Cancelled, Usage::default())
        .await
        .is_err());
    assert!(store.message(execution.id).await.unwrap().is_running());
    store
        .call(|c| {
            c.execute_batch("DROP TRIGGER reject_result")
                .map_err(|e| AshError::Storage(e.into()))
        })
        .await
        .unwrap();
    store
        .finish(execution.id, MessageResult::Cancelled, Usage::default())
        .await
        .unwrap();
    assert_eq!(
        store.message(notification).await.unwrap().input_mode(),
        Some(InputMode::Inject)
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn injected_input_cannot_start_work_but_does_not_block_a_later_followup() {
    let (_dir, store, parent, _, source) = fixture().await;
    let injected = MessageId::new();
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
        .claim_authorized(
            parent.selected_branch_id,
            crate::storage::StartPermission::Queued
        )
        .await
        .unwrap()
        .is_none());
    let followup = MessageId::new();
    store
        .send(
            parent.selected_branch_id,
            followup,
            "new work".into(),
            None,
            None,
        )
        .await
        .unwrap();
    let (anchor, _) = store
        .claim_authorized(
            parent.selected_branch_id,
            crate::storage::StartPermission::Queued,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(anchor.id, followup);
    assert!(store.message(injected).await.unwrap().is_pending());
    store.close().await.unwrap();
}

#[tokio::test]
async fn rejected_receipt_keeps_input_pending_and_usage_unchanged() {
    let (_dir, store, _, child, source) = fixture().await;
    store
        .send(
            child.selected_branch_id,
            MessageId::new(),
            "work".into(),
            Some(source.clone()),
            None,
        )
        .await
        .unwrap();
    let (_, execution) = store
        .claim(child.selected_branch_id)
        .await
        .unwrap()
        .unwrap();
    let input = MessageId::new();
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
    let receipt = Part::new(PartBody::Received {
        input_ids: vec![input, input],
    });
    assert!(store
        .confirm(
            execution.id,
            vec![receipt.clone()],
            Usage {
                input_tokens: 12,
                ..Default::default()
            },
            vec![(input, receipt.id), (input, receipt.id)]
        )
        .await
        .is_err());
    assert!(store.message(input).await.unwrap().is_pending());
    assert_eq!(
        store.message(execution.id).await.unwrap().usage(),
        Usage::default()
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn agent_creation_retries_keep_the_same_child_and_initial_input() {
    let (_dir, store, parent, mut child, source) = fixture().await;
    child.id = SessionId::new();
    child.selected_branch_id = BranchId::new();
    child.name = "协作模块开发".into();
    let input_id = MessageId::new();
    let spec = serde_json::json!({"name":"协作模块开发", "message":"task", "profile":"review"});
    let initial = (input_id, Input::user("task"));
    let (created_child, first, created) = store
        .create_agent(child.clone(), source.clone(), spec.clone(), initial.clone())
        .await
        .unwrap();
    assert!(created);
    assert_eq!(created_child.name, "协作模块开发");
    assert_eq!(first.input_mode(), Some(InputMode::Followup));
    let (retried_child, retry, created) = store
        .create_agent(child.clone(), source.clone(), spec, initial)
        .await
        .unwrap();
    assert!(!created);
    assert_eq!(retried_child.name, created_child.name);
    assert_eq!(retry.id, first.id);
    assert_eq!(
        store.pending(child.selected_branch_id).await.unwrap().len(),
        1
    );
    let mut renamed_child = child.clone();
    renamed_child.name = "独立审查".into();
    assert!(matches!(
        store
            .create_agent(
                renamed_child,
                source.clone(),
                serde_json::json!({"name":"独立审查", "message":"task", "profile":"review"}),
                (input_id, "task".into())
            )
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        store
            .create_agent(
                child,
                source,
                serde_json::json!({"name":"协作模块开发", "message":"changed"}),
                (input_id, "changed".into())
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
    let input = MessageId::new();
    store.call(move |c| c.execute_batch(&format!("CREATE TRIGGER reject_initial BEFORE INSERT ON messages WHEN NEW.id='{input}' BEGIN SELECT RAISE(ABORT,'initial failure'); END;")).map_err(|e| AshError::Storage(e.into()))).await.unwrap();
    assert!(store
        .create_agent(
            child,
            source,
            serde_json::json!({"message":"task"}),
            (input, "task".into())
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
        .send(
            child.selected_branch_id,
            MessageId::new(),
            "task".into(),
            Some(source),
            None,
        )
        .await
        .unwrap();
    let (_, execution) = store
        .claim(child.selected_branch_id)
        .await
        .unwrap()
        .unwrap();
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
        .finish(
            execution.id,
            MessageResult::Stopped(StopReason::EndTurn),
            Usage::default(),
        )
        .await
        .unwrap();
    let notice = store.message(notification_id(execution.id)).await.unwrap();
    assert_eq!(notice.branch_id, branch);
    store
        .select_branch(
            parent.id,
            parent.selected_branch_id,
            store.session(parent.id).await.unwrap().revision,
        )
        .await
        .unwrap();
    assert_eq!(store.message(notice.id).await.unwrap().branch_id, branch);
    assert!(store
        .pending(parent.selected_branch_id)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(store.pending(branch).await.unwrap().len(), 1);
    store.close().await.unwrap();
}
