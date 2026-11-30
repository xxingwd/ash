use ash_core::AshError;
use rusqlite::{
    trace::{TraceEvent, TraceEventCodes},
    StatementStatus,
};
use serde_json::{json, Value};

use super::*;

const STORED: &[Fact] = &[];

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
    let temporary = ItemCursor {
        turn_id: t,
        item_id: ItemId::new(),
        position: end.position + 2,
    };
    let temp_fact = Fact {
        cursor: temporary,
        direct: false,
        active: true,
        failed: false,
        tool: None,
    };
    let live = std::slice::from_ref(&temp_fact);
    let last = Some(temporary.position);

    let read = |c: &mut Connection, live: &[Fact], group: &ItemGroup| {
        use ItemPosition::{After, Anchor, Before, Latest};
        let mut measurements = Vec::new();
        for (label, position) in [
            ("directory latest", Latest),
            ("directory before", Before { cursor: anchor }),
            ("directory anchor", Anchor { cursor: anchor }),
            ("directory after", After { cursor: anchor }),
        ] {
            let (bounded, steps) = measure(c, |c| {
                select_page(c, s, t, position.clone(), last, live, workspace)
            });
            let (exact, exact_steps) = measure(c, |c| {
                select_page_exact(c, s, t, position, last, live, workspace)
            });
            let bounded = timeline_value(bounded);
            assert_eq!(bounded, timeline_value(exact), "{label}");
            measurements.push((label, bounded, steps, exact_steps));
        }
        for (label, position) in [
            ("group latest", Latest),
            (
                "group after",
                After {
                    cursor: group.start,
                },
            ),
        ] {
            let (bounded, steps) = measure(c, |c| {
                select_group_items(c, s, t, position.clone(), group.clone(), last, live)
            });
            let (exact, exact_steps) = measure(c, |c| {
                select_group_items_exact(c, s, t, position, group.clone(), last, live)
            });
            let bounded = group_value(bounded);
            assert_eq!(bounded, group_value(exact), "{label}");
            measurements.push((label, bounded, steps, exact_steps));
        }
        measurements
    };

    let live_group = ItemGroup {
        start,
        end: temporary,
    };
    let reads = |c: &mut Connection| {
        let mut measurements = read(c, STORED, &group);
        measurements.extend(read(c, live, &live_group));
        measurements
    };
    let baseline = reads(&mut c);
    // Only the indexed prefix changes; each cursor and visible result stays fixed.
    for pos in 0..PREFIX {
        put(&c, s, t, pos, direct("unrelated"));
    }
    let extended = reads(&mut c);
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

#[test]
fn live_directory_and_groups_match_exact_across_confirmation_cutoffs_and_holes() {
    use ItemPosition::{After, Anchor, Before, Latest};

    let (c, s, t) = fixture();
    let workspace = (ProjectId::new(), Path::new("/workspace"));
    let start = put(&c, s, t, 1, reasoning());
    let private = put(&c, s, t, 3, ItemBody::ContinuationReset);
    let stored_end = put(&c, s, t, 5, reasoning());
    let temp = |position| ItemCursor {
        turn_id: t,
        item_id: ItemId::new(),
        position,
    };
    let (next, blank, separator, trailing) = (temp(7), temp(8), temp(9), temp(11));
    let facts = [
        Fact {
            cursor: next,
            direct: false,
            active: true,
            failed: false,
            tool: None,
        },
        Fact {
            cursor: separator,
            direct: true,
            active: false,
            failed: false,
            tool: None,
        },
        Fact {
            cursor: trailing,
            direct: false,
            active: true,
            failed: false,
            tool: None,
        },
    ];
    let live = |live: &[Fact], stage| {
        for last in [
            None,
            Some(stored_end.position),
            Some(blank.position),
            Some(separator.position),
        ] {
            let cursors = [
                start,
                private,
                stored_end,
                next,
                blank,
                separator,
                trailing,
                ItemCursor {
                    item_id: ItemId::new(),
                    ..next
                },
                ItemCursor {
                    turn_id: TurnId::new(),
                    ..next
                },
            ];
            let positions = std::iter::once(Latest).chain(
                cursors
                    .into_iter()
                    .flat_map(|cursor| [Before { cursor }, Anchor { cursor }, After { cursor }]),
            );
            for position in positions {
                assert_eq!(
                    comparable(
                        select_page(&c, s, t, position.clone(), last, live, workspace),
                        timeline_value
                    ),
                    comparable(
                        select_page_exact(&c, s, t, position.clone(), last, live, workspace),
                        timeline_value
                    ),
                    "stage={stage} position={position:?} cutoff={last:?}",
                );
                for group in [
                    ItemGroup {
                        start,
                        end: stored_end,
                    }, // old end stays usable after extension
                    ItemGroup { start, end: next },
                    ItemGroup {
                        start,
                        end: trailing,
                    }, // a direct item splits this range
                    ItemGroup {
                        start: trailing,
                        end: trailing,
                    },
                    ItemGroup {
                        start: next,
                        end: next,
                    }, // earlier visible group member exists
                    ItemGroup { start, end: blank },
                ] {
                    assert_eq!(
                        comparable(
                            select_group_items(
                                &c,
                                s,
                                t,
                                position.clone(),
                                group.clone(),
                                last,
                                live
                            ),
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
                                live
                            ),
                            group_value
                        ),
                        "stage={stage} group={group:?} position={position:?} cutoff={last:?}",
                    );
                }
            }
        }
    };
    live(&facts, "temporary");
    let confirm = |cursor: ItemCursor, body: ItemBody| {
        c.execute(
            "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,?4,?5)",
            params![
                cursor.item_id.to_string(),
                s.to_string(),
                t.to_string(),
                cursor.position as i64,
                serde_json::to_string(&body).unwrap()
            ],
        )
        .unwrap();
    };
    confirm(next, reasoning());
    confirm(
        separator,
        message(MessageSource::Assistant, "confirmed", None),
    );
    // While the previous live snapshot still exists, stored topology/stats must
    // not double-count it. Group members prefer the stored item on overlap.
    live(&facts, "overlap");
    live(&facts[2..], "confirmed");
    c.execute(
        "UPDATE items SET body=?1 WHERE id=?2",
        params![
            serde_json::to_string(&ItemBody::Reasoning {
                text: "\u{3000}".into(),
                elapsed_seconds: 0,
            })
            .unwrap(),
            next.item_id.to_string()
        ],
    )
    .unwrap();
    live(&facts, "overlap with hidden stored body");
}

#[test]
fn part_overview_and_stored_classification_agree_on_public_facts() {
    use ash_core::{Item, ItemSummary, Part, PartBody};

    let (c, s, t) = fixture();
    let stored = StoredTurn::new(&c, s, t, None);
    let assistant = |text| message(MessageSource::Assistant, text, None);
    let image = || ItemBody::Message {
        source: MessageSource::Assistant,
        content: vec![MessageContent::Image {
            data: Default::default(),
            media_type: "image/png".into(),
            alt: None,
        }],
        submission: None,
        reply_to: None,
    };
    let cases = [
        (
            message(MessageSource::User, "\u{2003}", Some(InputMode::Followup)),
            None,
            Some(true),
        ),
        (
            assistant(" \u{85}\u{a0}\u{3000}"),
            Some(Part::assistant_message(MessageContent::Text {
                text: " \u{85}\u{a0}\u{3000}".into(),
            })),
            None,
        ),
        (
            assistant("\u{200b}"),
            Some(Part::assistant_message(MessageContent::Text {
                text: "\u{200b}".into(),
            })),
            Some(true),
        ),
        (
            assistant("\0x"),
            Some(Part::assistant_message(MessageContent::Text {
                text: "\0x".into(),
            })),
            Some(true),
        ),
        (
            image(),
            Some(Part::assistant_message(MessageContent::Image {
                data: Default::default(),
                media_type: "image/png".into(),
                alt: None,
            })),
            Some(false),
        ),
        (
            message(MessageSource::User, "steer", Some(InputMode::Steer)),
            None,
            Some(true),
        ),
        (
            message(MessageSource::User, "followup", Some(InputMode::Followup)),
            None,
            Some(true),
        ),
        (
            message(MessageSource::User, "inject", Some(InputMode::Inject)),
            None,
            Some(false),
        ),
        (
            ItemBody::Reasoning {
                text: "\u{2000}".into(),
                elapsed_seconds: 0,
            },
            Some(ItemBody::Reasoning {
                text: "\u{2000}".into(),
                elapsed_seconds: 0,
            }),
            None,
        ),
        (
            reasoning(),
            Some(ItemBody::Reasoning {
                text: "reasoning".into(),
                elapsed_seconds: 0,
            }),
            Some(false),
        ),
        (
            ItemBody::ContinuationReset,
            Some(ItemBody::ContinuationReset),
            None,
        ),
        (
            ItemBody::Summary {
                progress: ash_core::ItemSummary::Running {
                    started_at: "now".into(),
                },
            },
            Some(ItemBody::Summary {
                progress: ItemSummary::Running {
                    started_at: "now".into(),
                },
            }),
            Some(false),
        ),
        (
            ItemBody::Summary {
                progress: ash_core::ItemSummary::Failed {
                    elapsed_seconds: 1,
                    error: "failure".into(),
                },
            },
            Some(ItemBody::Summary {
                progress: ItemSummary::Failed {
                    elapsed_seconds: 1,
                    error: "failure".into(),
                },
            }),
            Some(false),
        ),
    ];
    let tool = |name: &str, path: String, progress: ToolProgress| {
        let call_id = ToolCallId::new();
        let preview = Box::new(ToolPreview {
            resource: Some(ToolResource::Edit { path }),
            ..Default::default()
        });
        (
            ItemBody::Tool {
                call_id: call_id.clone(),
                name: name.into(),
                preview: preview.clone(),
                progress: progress.clone(),
            },
            Some(ItemBody::Tool {
                call_id,
                name: name.into(),
                preview,
                progress,
            }),
            Some(false),
        )
    };
    let ok = || ToolProgress::Finished {
        input: json!({}),
        result: Ok(ash_core::ToolOutput::from("edited")),
    };
    let tools = [
        tool("edit", "src/a".into(), ok()),
        tool("edit", "界".repeat(1366), ok()), // byte cap, not a character cap
        tool("read", "src/a".into(), ok()),
        tool(
            "edit",
            "src/a".into(),
            ToolProgress::Preparing {
                input_text: String::new(),
            },
        ),
        tool(
            "edit",
            "src/a".into(),
            ToolProgress::Running { input: json!({}) },
        ),
        tool(
            "edit",
            "src/a".into(),
            ToolProgress::Finished {
                input: json!({}),
                result: Err("failure".into()),
            },
        ),
    ];
    for (pos, (body, part, expected)) in cases.into_iter().chain(tools).enumerate() {
        let pos = pos as u64;
        let cursor = put(&c, s, t, pos, body.clone());
        let stored_fact = stored.facts(pos, pos).unwrap().pop();
        let item = Item {
            id: cursor.item_id,
            session_id: s,
            turn_id: t,
            position: pos,
            body,
            provider: None,
        };
        let mut budget = crate::PAGE_BYTES;
        let view = ItemOverview::new(&item, crate::ItemDurability::Confirmed, &mut budget);
        let overview_fact = view.as_ref().and_then(from_live);
        assert_eq!(
            stored_fact.as_ref().map(|fact| fact.direct),
            expected,
            "{pos}: {:?}",
            item.body
        );
        assert_eq!(stored_fact, overview_fact, "{pos}: {:?}", item.body);
        if let Some(body) = part {
            let active = matches!(
                &body,
                ItemBody::Tool {
                    progress: ToolProgress::Preparing { .. } | ToolProgress::Running { .. },
                    ..
                } | ItemBody::Summary {
                    progress: ItemSummary::Running { .. }
                }
            );
            let part = Part {
                id: ash_core::PartId::from(uuid::Uuid::from(cursor.item_id)),
                body: PartBody::Output(body),
                provider: None,
            };
            assert_eq!(
                stored_fact,
                from_part(&part, t, pos, active),
                "{pos}: {:?}",
                part.body
            );
        }
    }
}
