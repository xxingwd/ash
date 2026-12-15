use super::*;
use crate::storage::session::tests::fixture_with_hidden_input;
use ash_core::{AshError, InputMode, QueueOrder, Submission};
use uuid::Uuid;

fn item(
    c: &Connection,
    scope: BranchScope,
    at: i64,
    kind: &str,
    body: serde_json::Value,
    preview: serde_json::Value,
) -> ItemId {
    let id = ItemId::new();
    c.execute(
        "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview) VALUES (?1,?2,?3,?4,?5,'public',?6,?7)",
        params![id.to_string(), scope.session_id.to_string(), scope.branch_id.to_string(), at, kind, body.to_string(), preview.to_string()],
    ).unwrap();
    id
}

fn text(
    c: &Connection,
    scope: BranchScope,
    at: i64,
    body: &str,
    preview: Option<&str>,
    incomplete: bool,
) -> ItemId {
    use serde_json::json;
    item(
        c,
        scope,
        at,
        "message",
        json!({"source":"assistant","text":body,"incomplete":incomplete}),
        json!({"source":"assistant","text":preview.unwrap_or(body),"truncated":preview.is_some(),"incomplete":incomplete}),
    )
}

fn response(c: &Connection, scope: BranchScope, at: i64) {
    c.execute(
        "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body) VALUES (?1,?2,?3,?4,'provider_erased','private',?5)",
        params![ItemId::new().to_string(), scope.session_id.to_string(), scope.branch_id.to_string(), at, serde_json::json!({"ends_response":true}).to_string()],
    ).unwrap();
}

fn closed(c: &Connection, scope: BranchScope, at: i64) {
    c.execute(
        "INSERT INTO branch_marks(branch_id,position,kind,execution_id,result) VALUES (?1,?2,'closed',?3,'done')",
        params![scope.branch_id.to_string(), at, Uuid::new_v4().to_string()],
    )
    .unwrap();
}

fn stored_span(
    c: &Connection,
    scope: BranchScope,
    first: i64,
    last: i64,
    parent: Option<(Uuid, i64)>,
) -> Uuid {
    let id = Uuid::new_v4();
    c.execute(
        "INSERT INTO history_spans VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![
            id.to_string(),
            scope.session_id.to_string(),
            scope.branch_id.to_string(),
            first,
            last,
            parent.map(|(span, _)| span.to_string()),
            parent.map(|(_, pos)| pos)
        ],
    )
    .unwrap();
    id
}

fn head(c: &Connection, scope: BranchScope, span: Uuid, at: i64, public: i64) {
    c.execute("UPDATE branches SET head_span_id=?2,head_position=?3,history_head=?4,next_position=?3+1 WHERE id=?1", params![scope.branch_id.to_string(), span.to_string(), at, public]).unwrap();
}

#[test]
fn copy_target_uses_anchor_closures_and_the_selected_cut() {
    use serde_json::json;
    let (mut c, selected, hidden, queued) = fixture_with_hidden_input();
    let old = text(&c, hidden, 1, "prior answer", None, false);
    response(&c, hidden, 2);
    closed(&c, hidden, 3);
    let anchor = text(&c, hidden, 4, "intermediate", None, false);
    let target = text(&c, hidden, 5, "final output", None, false);
    response(&c, hidden, 6);
    let detached = text(&c, hidden, 7, "detached sibling", None, false);
    closed(&c, hidden, 8);
    let p = stored_span(&c, hidden, 1, 8, None);
    head(&c, hidden, p, 8, 7);

    text(&c, selected, 7, "unfinished", None, true);
    let stored_image = json!({"kind":"image","media_type":"image/png"});
    let submission = Submission {
        original_branch_id: selected.branch_id,
        original_mode: InputMode::Inject,
        queue_order: QueueOrder(1),
        created_at: "2026-01-01T00:00:00Z".into(),
    };
    let image = item(
        &c,
        selected,
        8,
        "message",
        json!({"source":"user","submission":submission,"content":[stored_image]}),
        json!({}),
    );
    closed(&c, selected, 9);
    let open = text(
        &c,
        selected,
        10,
        "next committed slot is not closed",
        None,
        false,
    );
    let s = stored_span(&c, selected, 7, 10, Some((p, 6)));
    head(&c, selected, s, 10, 10);
    let owner = SessionOwner::load(&mut c, selected).unwrap();

    for requested in [anchor, image] {
        assert_eq!(
            owner.copy_target(&mut c, selected, requested).unwrap(),
            Some(CopyTarget {
                item_id: target,
                index: 0
            })
        );
    }
    assert_eq!(
        owner.copy_target(&mut c, selected, old).unwrap(),
        Some(CopyTarget {
            item_id: old,
            index: 0
        })
    );
    assert_eq!(owner.copy_target(&mut c, selected, open).unwrap(), None);
    for invalid in [detached, queued, ItemId::new()] {
        assert!(matches!(
            owner.copy_target(&mut c, selected, invalid),
            Err(AshError::App(AppError::NotFound))
        ));
    }
    assert!(owner.copy_target(&mut c, hidden, old).is_err());
}

#[test]
fn copy_target_blank_final_slot_masks_earlier_text() {
    let (mut c, selected, _, _) = fixture_with_hidden_input();
    let anchor = text(&c, selected, 1, "stale answer", None, false);
    text(&c, selected, 2, "\u{feff}\u{3000}\n", None, false);
    response(&c, selected, 3);
    closed(&c, selected, 4);
    let s = stored_span(&c, selected, 1, 4, None);
    head(&c, selected, s, 4, 2);
    let owner = SessionOwner::load(&mut c, selected).unwrap();
    assert_eq!(owner.copy_target(&mut c, selected, anchor).unwrap(), None);
}

#[test]
fn copy_target_does_not_promote_tool_response_text_to_an_answer() {
    use serde_json::json;
    let (mut c, selected, _, _) = fixture_with_hidden_input();
    let progress = text(&c, selected, 1, "I will check", None, false);
    item(&c, selected, 2, "tool", json!({}), json!({}));
    response(&c, selected, 3);
    closed(&c, selected, 4);
    let s = stored_span(&c, selected, 1, 4, None);
    head(&c, selected, s, 4, 2);
    let owner = SessionOwner::load(&mut c, selected).unwrap();
    assert_eq!(owner.copy_target(&mut c, selected, progress).unwrap(), None);
}

#[test]
fn copy_target_detail_returns_only_genuinely_truncated_authoritative_text() {
    use crate::session::ItemDetail;

    let (mut c, selected, hidden, _) = fixture_with_hidden_input();
    let full = "你好，完整的答复";
    let truncated = text(&c, selected, 1, full, Some("你好"), false);
    let already_complete = text(&c, selected, 2, full, None, false);
    let false_flag = text(&c, selected, 3, full, Some(full), false);
    let mismatched = text(&c, selected, 4, full, Some("different"), false);
    let detached = text(&c, hidden, 1, full, Some("你好"), false);
    let span = stored_span(&c, selected, 1, 4, None);
    head(&c, selected, span, 4, 4);
    let owner = SessionOwner::load(&mut c, selected).unwrap();
    let read = |item| owner.item_detail(&c, selected, item);
    let Some(ItemDetail::Message(detail)) = read(truncated).unwrap() else {
        panic!("missing committed message detail");
    };
    assert_eq!(
        detail.texts,
        [MessageDetailText {
            index: 0,
            text: full.into()
        }]
    );
    assert!(read(already_complete).unwrap().is_none());
    assert!(read(false_flag).is_err());
    assert!(read(mismatched).is_err());
    assert!(matches!(
        read(detached),
        Err(AshError::App(AppError::NotFound))
    ));
}
