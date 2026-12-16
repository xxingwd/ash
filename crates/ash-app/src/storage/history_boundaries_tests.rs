use super::super::{tests::fixture_with_hidden_input, *};
use crate::session_publication::{Delivery, Event};

fn at(value: u64) -> Position {
    Position::new(value).unwrap()
}

fn put_item(c: &Connection, scope: BranchScope, value: u64, kind: &str, public: bool) -> ItemId {
    let item = ItemId::new();
    let preview = match kind {
        "message" => r#"{"source":"assistant","text":"old","incomplete":false,"truncated":false}"#,
        "tool" => r#"{"call_id":"call_one","name":"calc","preview":"1","phase":"finished"}"#,
        _ => "null",
    };
    c.execute(
        "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview)
         VALUES (?1,?2,?3,?4,?5,?6,'null',?7)",
        params![
            item.to_string(),
            scope.session_id.to_string(),
            scope.branch_id.to_string(),
            integer(value).unwrap(),
            kind,
            if public { "public" } else { "private" },
            preview
        ],
    )
    .unwrap();
    item
}

fn mark(c: &Connection, owner: BranchScope, position: u64, kind: &str) {
    c.execute(
        "INSERT INTO branch_marks(branch_id,position,kind,execution_id,result) VALUES (?1,?2,?3,?4,?5)",
        params![owner.branch_id.to_string(), integer(position).unwrap(), kind, Uuid::new_v4().to_string(), (kind == "closed").then_some("done")],
    ).unwrap();
}

fn span(c: &Connection, owner: BranchScope, first: u64, end: u64, parent: Option<Cut>) -> Cut {
    let span = Uuid::new_v4();
    c.execute("INSERT INTO history_spans(id,session_id,owner_branch_id,first_position,last_position,parent_span_id,parent_position)
        VALUES (?1,?2,?3,?4,?5,?6,?7)", params![span.to_string(), owner.session_id.to_string(), owner.branch_id.to_string(),
            integer(first).unwrap(), integer(end).unwrap(), parent.map(|p| p.span.to_string()), parent.map(|p| integer(p.position.get()).unwrap())]).unwrap();
    Cut {
        span,
        position: at(end),
    }
}

fn head(c: &Connection, selected: BranchScope, cut: Cut, public: Option<u64>, next: u64) {
    c.execute("UPDATE branches SET head_span_id=?2,head_position=?3,history_head=?4,next_position=?5 WHERE id=?1",
        params![selected.branch_id.to_string(), cut.span.to_string(), integer(cut.position.get()).unwrap(), public.map(|n| integer(n).unwrap()), integer(next).unwrap()]).unwrap();
}

fn read(
    repo: &SessionOwner,
    c: &mut Connection,
    scope: BranchScope,
    direction: HistoryDirection,
    limit: usize,
) -> Vec<(ItemId, bool)> {
    repo.history(
        c,
        scope,
        HistoryRead {
            cut: HistoryCut::Head,
            direction,
            limit,
        },
    )
    .unwrap()
    .items
    .into_iter()
    .map(|mut item| (item.id(), *item.break_before_mut()))
    .collect()
}

#[test]
fn history_boundaries_use_visible_predecessors_across_exact_span_cuts() {
    let (mut c, selected, hidden_writer, _) = fixture_with_hidden_input();
    let root = put_item(&c, hidden_writer, 1, "message", true);
    mark(&c, hidden_writer, 2, "closed");
    let after_first = put_item(&c, hidden_writer, 3, "message", true);
    mark(&c, hidden_writer, 4, "closed");
    // The writer continued after the inherited cut, then moved to a new root.
    // Neither that later public Item nor a detached mark at the same numeric
    // slot belong to the selected branch's path.
    put_item(&c, hidden_writer, 5, "message", true);
    mark(&c, hidden_writer, 8, "closed");
    head(
        &c,
        hidden_writer,
        span(&c, hidden_writer, 8, 8, None),
        None,
        9,
    );
    let parent = Cut {
        position: at(4),
        ..span(&c, hidden_writer, 1, 5, None)
    };
    mark(&c, selected, 6, "input_accepted");
    put_item(&c, selected, 7, "context", false);
    let first_tool = put_item(&c, selected, 8, "tool", true);
    let next_tool = put_item(&c, selected, 10, "tool", true);
    head(
        &c,
        selected,
        span(&c, selected, 6, 10, Some(parent)),
        Some(10),
        11,
    );
    let repo = SessionOwner::load(&mut c, selected).unwrap();
    assert_eq!(
        read(&repo, &mut c, selected, HistoryDirection::Recent, 10),
        vec![
            (root, false),
            (after_first, true),
            (first_tool, true),
            (next_tool, false)
        ]
    );
    assert_eq!(
        read(&repo, &mut c, selected, HistoryDirection::Recent, 1),
        vec![(next_tool, false)]
    );
    assert_eq!(
        read(&repo, &mut c, selected, HistoryDirection::Before(at(10)), 1),
        vec![(first_tool, true)]
    );
    assert_eq!(
        read(&repo, &mut c, selected, HistoryDirection::After(at(3)), 1),
        vec![(first_tool, true)]
    );
}

#[tokio::test]
async fn history_boundaries_keep_live_claim_and_reloaded_item_identical() {
    let (mut c, selected, writer, _) = fixture_with_hidden_input();
    put_item(&c, writer, 1, "message", true);
    mark(&c, writer, 2, "closed");
    head(&c, selected, span(&c, writer, 1, 2, None), Some(1), 4);
    let execution = ExecutionId(Uuid::new_v4());
    c.execute(
        "UPDATE sessions SET consumed_through=1,execution_id=?1,execution_branch_id=?2 WHERE id=?3",
        params![
            execution.0.to_string(),
            selected.branch_id.to_string(),
            selected.session_id.to_string()
        ],
    )
    .unwrap();
    let item = ItemId::new();
    let mut repo = SessionOwner::load(&mut c, selected).unwrap();
    repo.send_text(&mut c, selected, item, InputMode::Steer, "new input")
        .unwrap();
    // Open after enqueue so the only expected batch is the claim.
    let mut watch = repo.open(&c, selected).unwrap().start_after_snapshot();
    let reserved = repo.reserve_inbox(&c, execution).unwrap().unwrap();
    assert_eq!(reserved.inputs[0].id, item);
    repo.accept_inbox(&mut c, execution, &[item], None).unwrap();
    let Some(Delivery::Batch(batch)) =
        tokio::time::timeout(std::time::Duration::from_secs(2), watch.recv())
            .await
            .unwrap()
    else {
        panic!("claim must publish")
    };
    let event = batch
        .events
        .iter()
        .find_map(|event| match event {
            Event::MessageAdded(message) => Some(message),
            _ => None,
        })
        .unwrap();
    assert_eq!(event.item.position, at(4));
    assert!(event.item.break_before);
    let reloaded = SessionOwner::load(&mut c, selected).unwrap();
    let saved = reloaded
        .confirmed_user_text(&mut c, selected, at(4))
        .unwrap()
        .unwrap();
    assert_eq!(&saved, event);
    assert_eq!(
        read(&reloaded, &mut c, selected, HistoryDirection::Recent, 1),
        vec![(item, true)]
    );
}

#[test]
fn page_queries_scale_with_spans_instead_of_items() {
    use super::super::tests::count_selects;
    let (mut c, selected, _, _) = fixture_with_hidden_input();
    for value in 1..=50 {
        put_item(&c, selected, value, "message", true);
    }
    head(&c, selected, span(&c, selected, 1, 50, None), Some(50), 51);
    let repo = SessionOwner::load(&mut c, selected).unwrap();
    let mut count = |limit| {
        count_selects(&mut c, |c| {
            assert_eq!(
                read(&repo, c, selected, HistoryDirection::Recent, limit).len(),
                limit
            );
        })
    };
    let single = count(1);
    let full = count(50);
    assert!(full <= single + 1, "one item {single}, full page {full}");
}

#[test]
fn pages_use_only_the_latest_close_between_public_items() {
    let (mut c, scope, _, _) = fixture_with_hidden_input();
    for value in [1, 4, 7, 9, 10] {
        put_item(&c, scope, value, "message", true);
    }
    put_item(&c, scope, 3, "context", false);
    for (position, duration) in [(2, Some(20)), (5, Some(50)), (6, None), (8, Some(80))] {
        c.execute(
            "INSERT INTO branch_marks(branch_id,position,kind,execution_id,result,elapsed_ms)
            VALUES (?1,?2,'closed',?3,'done',?4)",
            params![
                scope.branch_id.to_string(),
                position,
                Uuid::new_v4().to_string(),
                duration
            ],
        )
        .unwrap();
    }
    head(&c, scope, span(&c, scope, 1, 10, None), Some(10), 11);
    let repo = SessionOwner::load(&mut c, scope).unwrap();
    for direction in [
        HistoryDirection::After(at(1)),
        HistoryDirection::Before(at(10)),
    ] {
        let mut page = repo
            .history(
                &mut c,
                scope,
                HistoryRead {
                    cut: HistoryCut::Head,
                    direction,
                    limit: 3,
                },
            )
            .unwrap();
        assert!(page.more);
        assert_eq!(page.elapsed_before, [(at(4), 20), (at(9), 80)]);
        assert_eq!(
            page.items
                .iter_mut()
                .map(|item| (item.position(), *item.break_before_mut()))
                .collect::<Vec<_>>(),
            [(at(4), true), (at(7), true), (at(9), true)]
        );
    }
}

#[test]
fn oversized_replay_stops_before_scanning_older_spans() {
    use super::super::tests::count_selects;
    let (mut c, scope, _, _) = fixture_with_hidden_input();
    let mut cut = None;
    let mut reads = Vec::new();
    for i in 1..=2304 {
        cut = Some(span(&c, scope, i, i, cut));
        if i == 2049 || i == 2304 {
            reads.push(count_selects(&mut c, |c| {
                assert!(matches!(
                    model_history::project(c, scope, cut, &Input::user("next")),
                    Err(AshError::App(AppError::PayloadTooLarge))
                ));
            }));
        }
    }
    assert_eq!(reads[0], reads[1]);
    // Two reads per span (bounds and checkpoint), plus floor and one tool check per owner.
    assert!(reads[0] <= 2 * 2049 + 2);
}
