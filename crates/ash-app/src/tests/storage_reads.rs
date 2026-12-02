use super::*;
use rusqlite::trace::{TraceEvent, TraceEventCodes};

thread_local! {
    static READS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

async fn start_reads(store: &Store) {
    store
        .call(|c| {
            READS.with_borrow_mut(Vec::clear);
            c.trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(|event| {
                    if let TraceEvent::Stmt(statement, _) = event {
                        let sql = statement.sql();
                        if sql.trim_start().starts_with("SELECT") {
                            READS.with_borrow_mut(|reads| reads.push(sql.into_owned()));
                        }
                    }
                }),
            );
            Ok(())
        })
        .await
        .unwrap();
}

async fn finish_reads(store: &Store) -> Vec<String> {
    store
        .call(|c| {
            c.trace_v2(TraceEventCodes::empty(), None);
            Ok(READS.take())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn withdrawal_reads_the_header_parts_and_images_once_and_preserves_mode() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    let (input, _) = store
        .send_mode(
            branch,
            ItemId::new(),
            Input {
                content: vec![
                    ash_core::Content::Text("withdraw me".into()),
                    ash_core::Content::Image {
                        media_type: "image/png".into(),
                        data: vec![42; 1024].into(),
                    },
                ],
            },
            None,
            None,
            ash_core::InputMode::Steer,
        )
        .await
        .unwrap();
    start_reads(&store).await;
    let withdrawn = store.withdraw(session, input.id).await.unwrap();
    let reads = finish_reads(&store).await;
    assert_eq!(
        reads
            .iter()
            .filter(|sql| sql.contains("FROM item_images WHERE item_id="))
            .count(),
        1,
        "{reads:#?}"
    );
    assert_eq!(withdrawn.as_ref(), input.as_ref());
    assert!(
        matches!(&withdrawn.body, ItemBody::Message { submission: Some(submission), .. } if submission.original_mode == ash_core::InputMode::Steer)
    );
    assert!(
        matches!(store.turn(input.turn_id).await.unwrap().state, ash_core::TurnState::Withdrawn { first_item, .. } if first_item == input.id)
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn withdrawal_rejects_a_wrong_session_before_loading_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    let (input, _) = store
        .send_mode(
            branch,
            ItemId::new(),
            "queued".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    store
        .call(|c| {
            c.execute_batch(
                "DROP TRIGGER items_immutable; UPDATE items SET body='{\"kind\":\"message\"}';",
            )
            .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    start_reads(&store).await;
    assert!(matches!(
        store.withdraw(SessionId::new(), input.id).await,
        Err(AshError::App(AppError::NotFound))
    ));
    let reads = finish_reads(&store).await;
    assert_eq!(reads.len(), 1, "{reads:#?}");
    assert!(reads[0].contains("FROM items WHERE id="));
    assert!(matches!(
        store.withdraw(session, ItemId::new()).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert!(matches!(
        store.withdraw(session, input.id).await,
        Err(AshError::Storage(_))
    ));
    let revision = store.session(session).await.unwrap().revision;
    assert_eq!(revision, 1);
    store.close().await.unwrap();
}

#[tokio::test]
async fn reordering_reads_only_ids_for_the_project_sequence() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let first = store
        .register_project("first".into(), None, None)
        .await
        .unwrap();
    store
        .register_project("middle".into(), Some("metadata".repeat(1024)), None)
        .await
        .unwrap();
    let last = store
        .register_project("last".into(), None, None)
        .await
        .unwrap();
    start_reads(&store).await;
    store
        .reorder_project(last.id, Some(first.id))
        .await
        .unwrap();
    let reads = finish_reads(&store).await;
    assert_eq!(reads.len(), 3, "{reads:#?}");
    assert_eq!(
        reads[2],
        "SELECT id FROM projects WHERE id!=?1 ORDER BY sort_order"
    );
    store.close().await.unwrap();
}
