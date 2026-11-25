use super::{verify_items, write, SCHEMA};
use ash_core::{
    BranchId, Item, ItemBody, ItemId, MessageContent, MessageSource, SessionId, Turn, TurnId,
    TurnKind, TurnResult, TurnState, Usage,
};
use rusqlite::Connection;

fn import_images(db: &mut Connection, item_count: u8, image_size: usize) -> Vec<Item> {
    db.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    db.execute_batch(SCHEMA).unwrap();
    let turn = Turn {
        id: TurnId::new(),
        session_id: SessionId::new(),
        branch_id: BranchId::new(),
        created_at: "fixture".into(),
        state: TurnState::Finished {
            execution: TurnKind::Conversation,
            parent: None,
            started_at: "fixture".into(),
            finished_at: "fixture".into(),
            result: TurnResult::Yielded,
            usage: Usage::default(),
            consumed_through: None,
        },
    };
    let items: Vec<_> = (1..=item_count)
        .rev()
        .map(|n| Item {
            id: ItemId::from(uuid::Uuid::from_u128(n.into())),
            session_id: turn.session_id,
            turn_id: turn.id,
            position: u64::from(item_count - n),
            body: ItemBody::Message {
                source: MessageSource::Assistant,
                content: vec![
                    MessageContent::Text {
                        text: "fixture".into(),
                    },
                    MessageContent::Image {
                        media_type: "image/png".into(),
                        data: vec![n; image_size].into(),
                        alt: None,
                    },
                ],
                submission: None,
                reply_to: None,
            },
            provider: None,
        })
        .collect();
    write(db, &[turn], &items, &[]).unwrap();
    items
}

#[test]
fn ordered_readback_checks_sparse_slots_in_multiple_items() {
    let mut db = Connection::open_in_memory().unwrap();
    let expected = import_images(&mut db, 4, 17);
    assert_eq!(verify_items(&db, &expected).unwrap(), 4);
}

#[test]
fn ordered_readback_rejects_missing_image_at_end() {
    let mut db = Connection::open_in_memory().unwrap();
    let expected = import_images(&mut db, 3, 17);
    db.execute_batch(
        "DROP TRIGGER item_images_retain;
         DELETE FROM item_images WHERE item_id=(SELECT max(item_id) FROM item_images);",
    )
    .unwrap();
    assert_eq!(
        verify_items(&db, &expected).unwrap_err().to_string(),
        "storage: missing target image content"
    );
}

#[test]
fn ordered_readback_rejects_extra_image_after_last_expected_row() {
    let mut db = Connection::open_in_memory().unwrap();
    let expected = import_images(&mut db, 3, 17);
    db.execute_batch(
        "INSERT INTO item_images(item_id,content_index,data)
         SELECT item_id,2,data FROM item_images ORDER BY item_id DESC LIMIT 1;",
    )
    .unwrap();
    assert_eq!(
        verify_items(&db, &expected).unwrap_err().to_string(),
        "storage: unexpected target image content"
    );
}

#[test]
fn ordered_readback_rejects_shifted_content_index_even_if_bytes_match() {
    let mut db = Connection::open_in_memory().unwrap();
    let expected = import_images(&mut db, 3, 17);
    db.execute_batch(
        "DROP TRIGGER item_images_immutable;
         UPDATE item_images SET content_index=0 WHERE item_id=(SELECT min(item_id) FROM item_images);",
    )
    .unwrap();
    assert_eq!(
        verify_items(&db, &expected).unwrap_err().to_string(),
        "storage: target image content has an unexpected item or index"
    );
}

#[test]
fn ordered_readback_rejects_duplicate_inline_image_bytes() {
    let mut db = Connection::open_in_memory().unwrap();
    let expected = import_images(&mut db, 3, 17);
    db.execute_batch(
        "DROP TRIGGER items_immutable;
         UPDATE items SET body=json_set(body,'$.content[1].data',json('[1]'))
         WHERE id=(SELECT min(id) FROM items);",
    )
    .unwrap();
    assert_eq!(
        verify_items(&db, &expected).unwrap_err().to_string(),
        "storage: target image bytes must not be duplicated in JSON"
    );
}

// Run each mode in a fresh release test process so the high-water marks are independent:
// ASH_MIGRATE_IMAGE_RSS_MODE=collected|streamed cargo test --release -p ash-migrate --lib \
//     synthetic_image_readback_peak_rss -- --ignored --nocapture
#[cfg(target_os = "linux")]
#[test]
#[ignore = "measures Linux peak RSS with 128 MiB of synthetic BLOBs"]
fn synthetic_image_readback_peak_rss() {
    fn peak_rss() -> String {
        std::fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .find(|line| line.starts_with("VmHWM:"))
            .unwrap()
            .to_owned()
    }

    let dir = tempfile::tempdir().unwrap();
    let mut db = Connection::open(dir.path().join("staged.sqlite3")).unwrap();
    let expected = import_images(&mut db, 128, 1024 * 1024);
    let before = peak_rss();
    let started = std::time::Instant::now();
    let mode = std::env::var("ASH_MIGRATE_IMAGE_RSS_MODE").unwrap_or_else(|_| "streamed".into());
    match mode.as_str() {
        "collected" => {
            let mut expected: Vec<_> = expected.iter().collect();
            expected.sort_unstable_by_key(|item| item.id);
            let actual = super::read(&db).unwrap();
            assert!(expected.into_iter().eq(actual.items.iter()));
        }
        "streamed" => assert_eq!(verify_items(&db, &expected).unwrap(), 128),
        _ => panic!("expected collected or streamed measurement mode"),
    }
    println!(
        "{mode}: before {before}; after {}; elapsed {:?}",
        peak_rss(),
        started.elapsed()
    );
}
