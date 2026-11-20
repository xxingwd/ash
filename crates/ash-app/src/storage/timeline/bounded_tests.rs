use ash_core::AshError;
use rusqlite::{
    trace::{TraceEvent, TraceEventCodes},
    StatementStatus,
};
use serde_json::{json, Value};

use super::*;

const STORED: SelectionLive<'static> = SelectionLive {
    identities: &[],
    facts: &[],
};

fn comparable<T>(result: Result<T>, value: fn(T) -> Value) -> std::result::Result<Value, AppError> {
    match result {
        Ok(selection) => Ok(value(selection)),
        Err(AshError::App(error)) => Err(error),
        Err(other) => panic!("unexpected selection error: {other:?}"),
    }
}

fn selected_item_value(item: turn_reads::SelectedItem) -> Value {
    match item {
        turn_reads::SelectedItem::Stored(item) => json!({"stored": item}),
        turn_reads::SelectedItem::Temporary(cursor) => json!({"temporary": cursor}),
    }
}

fn timeline_value(selection: SelectedTimeline) -> Value {
    let rows: Vec<_> = selection
        .rows
        .into_iter()
        .map(|row| match row {
            SelectedRow::Item(item) => selected_item_value(item),
            SelectedRow::Group {
                start,
                end,
                item_count,
                stats,
                active,
                failed,
            } => json!({"start": start, "end": end, "count": item_count,
                        "stats": stats, "active": active, "failed": failed}),
        })
        .collect();
    let mut value = json!({"range": selection.range, "rows": rows});
    value["range"]["range_id"] = Value::Null;
    value
}

fn group_value(selection: turn_reads::SelectedPage) -> Value {
    let items: Vec<_> = selection
        .items
        .into_iter()
        .map(selected_item_value)
        .collect();
    let mut value = json!({"range": selection.range, "items": items});
    value["range"]["range_id"] = Value::Null;
    value
}

#[test]
fn directory_matches_exact_at_group_edges_and_branch_cutoffs() {
    use ItemPosition::{After, Anchor, Before, Latest};

    let (c, s, t) = fixture();
    let workspace = (ProjectId::new(), Path::new("/workspace"));
    let start = put(&c, s, t, 3, reasoning());
    let private = put(&c, s, t, 4, ItemBody::ContinuationReset);
    let edits: Vec<_> = [(6, "src/a"), (8, "src/../src/a")]
        .into_iter()
        .map(|(position, path)| {
            put(
                &c,
                s,
                t,
                position,
                ItemBody::Tool {
                    call_id: ToolCallId::new(),
                    name: "edit".into(),
                    preview: Box::new(ToolPreview {
                        resource: Some(ToolResource::Edit { path: path.into() }),
                        ..Default::default()
                    }),
                    progress: ToolProgress::Finished {
                        input: json!({}),
                        result: Ok(ash_core::ToolOutput::from("edited")),
                    },
                },
            )
        })
        .collect();
    for (position, progress) in [
        (10, ToolProgress::Running { input: json!({}) }),
        (
            12,
            ToolProgress::Finished {
                input: json!({}),
                result: Err("failed".into()),
            },
        ),
    ] {
        put(
            &c,
            s,
            t,
            position,
            ItemBody::Tool {
                call_id: ToolCallId::new(),
                name: "bash".into(),
                preview: Default::default(),
                progress,
            },
        );
    }
    let blank = put(
        &c,
        s,
        t,
        13,
        message(MessageSource::Assistant, "\n\u{3000}", None),
    );
    let answer = put(
        &c,
        s,
        t,
        15,
        message(MessageSource::Assistant, "answer", None),
    );
    let trailing = put(&c, s, t, 21, reasoning());
    put(&c, s, t, 22, ItemBody::ContinuationReset);

    let inner = edits[0];
    let positions = [
        Latest,
        Before { cursor: inner },
        Anchor { cursor: inner },
        After { cursor: inner },
        Anchor { cursor: answer },
        After { cursor: trailing },
        Anchor { cursor: private },
        Anchor { cursor: blank },
        Anchor {
            cursor: ItemCursor {
                item_id: ItemId::new(),
                ..start
            },
        },
    ];
    for last in [
        None,
        Some(private.position),
        Some(edits[1].position),
        Some(blank.position),
    ] {
        for position in &positions {
            assert_eq!(
                comparable(
                    select_page(&c, s, t, position.clone(), last, STORED, workspace),
                    timeline_value
                ),
                comparable(
                    select_page_exact(&c, s, t, position.clone(), last, STORED, workspace),
                    timeline_value
                ),
                "position={position:?} cutoff={last:?}"
            );
        }
    }

    let clipped = select_page(&c, s, t, Latest, Some(blank.position), STORED, workspace).unwrap();
    assert!(matches!(
        &clipped.rows[..],
        [SelectedRow::Group { start: first, item_count: 5, stats, active: true, failed: true, .. }]
            if *first == start && stats.tool_calls == 4 && stats.edited_files == Some(1)
                && stats.coverage == StatsCoverage::Loaded
    ));
}

#[test]
fn group_items_match_exact_for_prefixes_hidden_cursors_and_conflicts() {
    use ItemPosition::{After, Anchor, Before, Latest};

    let (c, s, t) = fixture();
    let start = put(&c, s, t, 4, reasoning());
    let private = put(&c, s, t, 7, ItemBody::ContinuationReset);
    let middle = put(&c, s, t, 8, reasoning());
    let end = put(&c, s, t, 14, reasoning());
    put(
        &c,
        s,
        t,
        16,
        message(MessageSource::Assistant, "separator", None),
    );
    let later = put(&c, s, t, 19, reasoning());
    let positions = [
        Latest,
        Before { cursor: start },
        Before { cursor: end },
        Anchor { cursor: middle },
        Anchor { cursor: private },
        After { cursor: start },
        After { cursor: middle },
        After { cursor: end },
    ];
    for group in [
        ItemGroup { start, end },
        ItemGroup { start, end: middle },
        ItemGroup { start: middle, end },
        ItemGroup { start, end: later },
        ItemGroup {
            start,
            end: private,
        },
    ] {
        for last in [None, Some(middle.position)] {
            for position in &positions {
                assert_eq!(
                    comparable(
                        select_group_items(&c, s, t, position.clone(), group.clone(), last, STORED),
                        group_value
                    ),
                    comparable(
                        select_group_items_exact(
                            &c,
                            s,
                            t,
                            position.clone(),
                            group.clone(),
                            last,
                            STORED
                        ),
                        group_value
                    ),
                    "group={group:?} position={position:?} cutoff={last:?}"
                );
            }
        }
    }
}

thread_local! {
    static VM_STEPS: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}

fn measure<T>(c: &mut Connection, run: impl FnOnce(&Connection) -> Result<T>) -> (T, i64) {
    VM_STEPS.set(0);
    c.trace_v2(
        TraceEventCodes::SQLITE_TRACE_PROFILE,
        Some(|event| {
            if let TraceEvent::Profile(statement, _) = event {
                VM_STEPS
                    .set(VM_STEPS.get() + i64::from(statement.get_status(StatementStatus::VmStep)));
            }
        }),
    );
    let result = run(c);
    c.trace_v2(TraceEventCodes::empty(), None);
    (result.unwrap(), VM_STEPS.get())
}

#[test]
fn directory_and_group_reads_do_not_scan_unrelated_same_turn_prefix() {
    const PREFIX: u64 = 4_096;
    let (mut c, s, t) = fixture();
    // sqlite3_stmt_status is cumulative for a cached statement, even after reset.
    c.set_prepared_statement_cache_capacity(0);
    let workspace = (ProjectId::new(), Path::new("/workspace"));
    let window = crate::ITEM_LIMIT as u64;
    let direct = |text| message(MessageSource::Assistant, text, None);
    let pivot = PREFIX + window + 1;
    let anchor = put(&c, s, t, pivot, direct("anchor"));
    for pos in PREFIX..PREFIX + 3 * window + 1 {
        if pos != pivot {
            put(&c, s, t, pos, direct("tail"));
        }
    }
    let start = put(&c, s, t, PREFIX + 3 * window + 1, reasoning());
    for i in 1..2 * window {
        put(&c, s, t, start.position + 2 * i, reasoning());
    }
    let end = put(&c, s, t, start.position + 4 * window, reasoning());
    let group = ItemGroup { start, end };
    let last = Some(end.position);

    let read = |c: &mut Connection| {
        use ItemPosition::{After, Anchor, Before, Latest};
        let mut measurements = Vec::new();
        for (label, position) in [
            ("directory latest", Latest),
            ("directory before", Before { cursor: anchor }),
            ("directory anchor", Anchor { cursor: anchor }),
            ("directory after", After { cursor: anchor }),
        ] {
            let (bounded, steps) = measure(c, |c| {
                select_page(c, s, t, position.clone(), last, STORED, workspace)
            });
            let (exact, exact_steps) = measure(c, |c| {
                select_page_exact(c, s, t, position, last, STORED, workspace)
            });
            let bounded = timeline_value(bounded);
            assert_eq!(bounded, timeline_value(exact), "{label}");
            measurements.push((label, bounded, steps, exact_steps));
        }
        let (bounded, steps) = measure(c, |c| {
            select_group_items(c, s, t, Latest, group.clone(), last, STORED)
        });
        let (exact, exact_steps) = measure(c, |c| {
            select_group_items_exact(c, s, t, Latest, group.clone(), last, STORED)
        });
        let bounded = group_value(bounded);
        assert_eq!(bounded, group_value(exact), "group latest");
        measurements.push(("group latest", bounded, steps, exact_steps));
        measurements
    };

    let baseline = read(&mut c);
    // Only the indexed prefix changes; each cursor and visible result stays fixed.
    for pos in 0..PREFIX {
        put(&c, s, t, pos, direct("unrelated"));
    }
    let extended = read(&mut c);
    for ((label, expected, baseline, exact_baseline), (_, actual, steps, exact_steps)) in
        baseline.into_iter().zip(extended)
    {
        eprintln!(
            "{label}: bounded VM {baseline} -> {steps}; exact VM {exact_baseline} -> {exact_steps}"
        );
        assert_eq!(actual, expected, "{label}");
        assert!(
            exact_steps >= exact_baseline + PREFIX as i64,
            "{label}: exact reference did not traverse the prefix"
        );
        assert!(
            baseline > 0 && steps <= baseline + 128,
            "{label}: SQLite VM work grew {baseline} -> {steps}"
        );
    }
}
