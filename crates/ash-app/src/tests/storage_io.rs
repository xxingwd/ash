//! Query-level regressions for rejecting bad headers and slicing history before payload reads.
use super::*;
use crate::storage::transactions::{self, Admission, Confirmation, SubmissionRequest};
use ash_core::{Content, InputMode, ItemRef, MessageContent, MessageSource, Reference, TurnId};
use std::cell::RefCell;

thread_local! { static SQL: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) }; }
fn trace(event: rusqlite::trace::TraceEvent<'_>) {
    if let rusqlite::trace::TraceEvent::Stmt(stmt, _) = event {
        if let Some(sql) = stmt.expanded_sql() {
            SQL.with(|values| values.borrow_mut().push(sql));
        }
    }
}
fn take_sql() -> Vec<String> {
    SQL.with(|values| std::mem::take(&mut *values.borrow_mut()))
}
fn submission(branch_id: BranchId, text: &str) -> SubmissionRequest {
    SubmissionRequest {
        branch_id,
        item_id: ItemId::new(),
        turn_id: TurnId::new(),
        input: Input::user(text),
        source: MessageSource::User,
        mode: InputMode::Followup,
        reply_to: None,
        created_at: "2026-01-01T00:00:01Z".into(),
    }
}

#[tokio::test]
async fn conflicting_submission_headers_reject_without_reading_image_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    store
        .call(move |c| {
            let mut request = submission(branch, "source");
            request.input.content.push(Content::Image {
                media_type: "image/png".into(),
                data: vec![1, 2, 3].into(),
            });
            transactions::submit(c, &request)?;
            c.execute_batch("DROP TRIGGER item_images_retain;").unwrap();
            c.execute(
                "DELETE FROM item_images WHERE item_id=?1",
                [request.item_id.to_string()],
            )
            .unwrap();
            let reference = Reference::Item {
                target: ItemRef {
                    session_id: session,
                    item_id: request.item_id,
                    content_index: None,
                },
            };
            for variant in 0..3 {
                let mut changed = request.clone();
                match variant {
                    0 => changed.mode = InputMode::Steer,
                    1 => changed.reply_to = Some(reference.clone()),
                    _ => {
                        changed.source = MessageSource::Agent {
                            source: reference.clone(),
                        }
                    }
                }
                take_sql();
                c.trace_v2(
                    rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT,
                    Some(trace),
                );
                let result = transactions::submit(c, &changed);
                c.trace_v2(rusqlite::trace::TraceEventCodes::empty(), None);
                let sql = take_sql();
                assert!(
                    matches!(result, Err(AshError::App(AppError::Conflict))),
                    "{result:?}"
                );
                assert!(
                    sql.iter().any(|q| q.contains("json_extract(body")),
                    "{sql:?}"
                );
                assert!(
                    !sql.iter()
                        .any(|q| q.to_ascii_lowercase().contains("from item_images")),
                    "{sql:?}"
                );
            }
            assert!(matches!(
                transactions::submit(c, &request),
                Err(AshError::Storage(_))
            ));
            Ok(())
        })
        .await
        .unwrap();
    store.close().await.unwrap();
}

#[tokio::test]
async fn edit_never_reads_discarded_suffix_images_or_provider_and_keeps_prefix_image() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    store
        .call(move |c| {
            let mut first = submission(branch, "original");
            first.input.content.push(Content::Image {
                media_type: "image/png".into(),
                data: vec![7, 8, 9].into(),
            });
            transactions::submit(c, &first)?;
            let turn =
                transactions::admit(c, branch, Admission::Queued, "2026-01-01T00:00:02Z")?.unwrap();
            let suffix = Item {
                id: ItemId::new(),
                session_id: session,
                turn_id: turn.id,
                position: 1,
                body: ItemBody::Message {
                    source: MessageSource::Assistant,
                    content: vec![MessageContent::Image {
                        media_type: "image/png".into(),
                        data: vec![4, 5, 6].into(),
                        alt: None,
                    }],
                    submission: None,
                    reply_to: None,
                },
                provider: None,
            };
            transactions::confirm(
                c,
                turn.id,
                &Confirmation {
                    expected_next_position: 1,
                    items: vec![suffix.clone()],
                    consume: vec![],
                    accept_initial: true,
                    usage: Usage::default(),
                },
            )?;
            transactions::finish(
                c,
                turn.id,
                TurnResult::Yielded,
                Usage::default(),
                "2026-01-01T00:00:03Z",
            )?;
            c.execute_batch("DROP TRIGGER items_immutable; DROP TRIGGER item_images_retain;")
                .unwrap();
            c.execute(
                "UPDATE items SET provider='\"malformed\"' WHERE id=?1",
                [suffix.id.to_string()],
            )
            .unwrap();
            c.execute(
                "DELETE FROM item_images WHERE item_id=?1",
                [suffix.id.to_string()],
            )
            .unwrap();
            take_sql();
            c.trace_v2(
                rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT,
                Some(trace),
            );
            let result = transactions::edit(c, first.item_id, BranchId::new());
            c.trace_v2(rusqlite::trace::TraceEventCodes::empty(), None);
            let sql = take_sql();
            let (_, draft) = result.expect("discarded suffix must not be read");
            assert_eq!(draft, first.input);
            let image_reads: Vec<_> = sql
                .iter()
                .filter(|q| q.to_ascii_lowercase().contains("from item_images"))
                .collect();
            assert!(
                image_reads
                    .iter()
                    .any(|q| q.contains(&first.item_id.to_string())),
                "{sql:?}"
            );
            assert!(
                !image_reads
                    .iter()
                    .any(|q| q.contains(&suffix.id.to_string())),
                "{sql:?}"
            );
            Ok(())
        })
        .await
        .unwrap();
    store.close().await.unwrap();
}
