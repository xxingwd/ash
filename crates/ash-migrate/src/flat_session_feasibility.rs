//! Stage 1 only: compare persisted schema-47 paths with the proposed flat invariants.
use super::flat_session_plan::{build, Cut, Placement, Plan};
use ash_core::{ItemBody, ItemId, TurnCursor, TurnHead, TurnState};
use rusqlite::{params, Connection};

// Used only for these fixtures: nonempty text messages vs. private turn ends.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Fact {
    Public { id: ItemId, body: ItemBody },
    End(TurnCursor),
}

fn decode_path(db: &Connection, branch: &str) -> Vec<(String, Fact)> {
    let head: Option<String> = db
        .query_row("SELECT head FROM branches WHERE id=?1", [branch], |r| {
            r.get(0)
        })
        .unwrap();
    let mut cursor = head.map(|head| match serde_json::from_str(&head).unwrap() {
        TurnHead::Fixed { cursor } => cursor,
        TurnHead::Running { .. } => panic!("stopped fixture must have a fixed head"),
    });
    let mut segments = Vec::new();
    while let Some(cut) = cursor {
        let (turn, item_limit) = match cut {
            TurnCursor::ThroughItem { turn_id, item_id } => (turn_id, Some(item_id)),
            TurnCursor::EndOfTurn { turn_id } => (turn_id, None),
        };
        let turn = turn.to_string();
        let (owner, state): (String, String) = db
            .query_row(
                "SELECT branch_id,state FROM turns WHERE id=?1",
                [&turn],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let TurnState::Finished { parent, .. } = serde_json::from_str(&state).unwrap() else {
            panic!("stopped fixture must contain only finished turns on its paths");
        };
        let limit: Option<i64> = item_limit.map(|item| {
            db.query_row(
                "SELECT position FROM items WHERE turn_id=?1 AND id=?2",
                params![turn, item.to_string()],
                |r| r.get(0),
            )
            .unwrap()
        });
        let mut segment: Vec<_> = db
            .prepare("SELECT id,body FROM items WHERE turn_id=?1 AND (?2 IS NULL OR position<=?2) ORDER BY position")
            .unwrap()
            .query_map(params![turn, limit], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .map(|row| {
                let (id, body) = row.unwrap();
                let body = serde_json::from_str(&body).unwrap();
                assert!(matches!(body, ItemBody::Message { .. }));
                (owner.clone(), Fact::Public { id: id.parse().unwrap(), body })
            })
            .collect();
        if item_limit.is_none() {
            segment.push((owner, Fact::End(cut)));
        }
        segments.push(segment);
        cursor = parent;
    }
    segments.into_iter().rev().flatten().collect()
}

#[test]
fn flat_session_span_keeps_visible_history_detached_from_its_writer_head() {
    let source = Connection::open_in_memory().unwrap();
    source
        .execute_batch(
            &[
                include_str!("v27/storage/schema27/base.sql"),
                include_str!("v27/storage/schema27/messages.sql"),
                include_str!("v27/storage/schema27/bots.sql"),
                include_str!("v27/storage/schema27/operations.sql"),
                include_str!("v27/storage/schema27/workspaces.sql"),
                include_str!("v27/storage/schema27/goals.sql"),
                "PRAGMA user_version=27; COMMIT; PRAGMA foreign_keys=ON;",
            ]
            .concat(),
        )
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let project = ash_core::ProjectId::new().to_string();
    let session = ash_core::SessionId::new().to_string();
    let writer = ash_core::BranchId::new().to_string();
    let reader = ash_core::BranchId::new().to_string();
    let input = ash_core::MessageId::new().to_string();
    let turn = ash_core::MessageId::new().to_string();
    let config = serde_json::to_string(&ash_agent::AgentConfig::new(
        ash_core::ModelId::new("fixture/model"),
        None,
        None,
    ))
    .unwrap();
    source.execute_batch("BEGIN").unwrap();
    source
        .execute(
            "INSERT INTO projects(id,directory) VALUES (?1,?2)",
            params![project, dir.path().to_str().unwrap()],
        )
        .unwrap();
    source.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES (?1,?2,?1,?3,'fixture',?4,'2026-01-01','2026-01-01')", params![session, project, reader, config]).unwrap();
    source
        .execute(
            "INSERT INTO session_workspaces(session_id,project_id) VALUES (?1,?2)",
            params![session, project],
        )
        .unwrap();
    source
        .execute(
            "INSERT INTO branches(id,session_id,request,next_queue) VALUES (?1,?2,'null',2)",
            params![writer, session],
        )
        .unwrap();
    source.execute(r#"INSERT INTO messages(id,session_id,branch_id,role,kind,input_origin,queue_order,delivery_kind,created_at) VALUES (?1,?2,?3,'user','normal','{"kind":"user"}',1,'queued','2026-01-01')"#, params![input, session, writer]).unwrap();
    source.execute(r#"INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES (?1,?2,0,'text','{"kind":"text","text":"retained input"}')"#, params![ash_core::PartId::new().to_string(), input]).unwrap();
    source
        .execute(
            "UPDATE messages SET depth=0,delivery_kind='claimed',delivery_by=?2 WHERE id=?1",
            params![input, turn],
        )
        .unwrap();
    let stopped = serde_json::to_string(&crate::legacy::MessageResult::Stopped(
        ash_core::StopReason::EndTurn,
    ))
    .unwrap();
    source.execute("INSERT INTO messages(id,session_id,branch_id,parent_id,depth,role,kind,execution_kind,started_at,finished_at,result,created_at) VALUES (?1,?2,?3,?4,1,'assistant','normal','finished','2026-01-01','2026-01-01',?5,'2026-01-01')", params![turn, session, writer, input, stopped]).unwrap();
    source.execute("INSERT INTO branches(id,session_id,fork_message_id,head_message_id,request) VALUES (?1,?2,?3,?3,'null')", params![reader, session, turn]).unwrap();
    source.execute_batch("COMMIT").unwrap();

    // Establish validity with the shipped upgrader, not just INSERTs into loose SQL constraints.
    let mut v47 = Connection::open_in_memory().unwrap();
    let report = super::prepare(&source, &mut v47, false).unwrap();
    assert_eq!((report.source_schema, report.target_schema), (27, 47));
    let mut unused = Connection::open_in_memory().unwrap();
    super::prepare(&v47, &mut unused, false).unwrap();
    let selected: String = v47
        .query_row("SELECT selected_branch_id FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(selected, reader);

    let a = decode_path(&v47, &writer);
    let b = decode_path(&v47, &reader);
    assert!(a.is_empty());
    let [(
        owner,
        Fact::Public {
            body: ItemBody::Message { content, .. },
            ..
        },
    ), (end_owner, Fact::End(TurnCursor::EndOfTurn { turn_id }))] = b.as_slice()
    else {
        panic!("expected one public input and its private turn end, got {b:?}");
    };
    assert_eq!(
        content,
        &[ash_core::MessageContent::Text {
            text: "retained input".into()
        }]
    );
    assert_eq!(owner, &writer);
    assert_eq!(end_owner, &writer);
    assert_eq!(turn_id.to_string(), turn);
    // A has no visible history, so a prefix of A's HEAD could never supply B's facts.
    let plan = build(&v47).unwrap();
    let target = SpanFixture::from_plan(&plan);
    let reader_head = target.branch_cut(&reader, false);
    assert_eq!(target.selected(), reader);
    assert_eq!(target.path(target.branch_cut(&writer, false)), a);
    assert_eq!(target.path(reader_head), b);
    assert_eq!(target.branch_cut(&reader, true), reader_head);

    // A starts a new root at its planned high-water. Neither root gains the other's history.
    let writer_id = writer.parse().unwrap();
    let next = plan.branches[&writer_id].next_position;
    assert!(next > reader_head.unwrap().1);
    let root = target.span(&writer, next, next, None);
    let new_item = message("new root");
    target.fact(&writer, next, &new_item);
    assert_eq!(target.path(Some(Cut(root, next))), [(writer, new_item)]);
    assert_eq!(target.path(reader_head), b);
}

/// Disposable SQL projection of the proposed seam, not candidate production DDL.
struct SpanFixture(Connection);

impl SpanFixture {
    fn new() -> Self {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE spans(id INTEGER PRIMARY KEY, owner TEXT NOT NULL,
                 first INTEGER NOT NULL, last INTEGER NOT NULL, parent INTEGER, parent_cut INTEGER);
             CREATE TABLE facts(owner TEXT NOT NULL, position INTEGER, body TEXT NOT NULL,
                 item_id TEXT UNIQUE, UNIQUE(owner,position));
             CREATE TABLE queue(owner TEXT NOT NULL, queue_order INTEGER NOT NULL,
                 item_id TEXT NOT NULL UNIQUE REFERENCES facts(item_id), PRIMARY KEY(owner,queue_order));
             CREATE TABLE withdrawn(item_id TEXT PRIMARY KEY REFERENCES facts(item_id), at TEXT NOT NULL);
             CREATE TABLE branches(id TEXT PRIMARY KEY, head INTEGER, head_pos INTEGER,
                 fork INTEGER, fork_pos INTEGER, next_position INTEGER NOT NULL, next_queue INTEGER NOT NULL);
             CREATE TABLE sessions(id TEXT PRIMARY KEY, selected TEXT NOT NULL REFERENCES branches(id));",
        )
        .unwrap();
        Self(db)
    }

    fn from_plan(plan: &Plan) -> Self {
        let target = Self::new();
        for span in &plan.spans {
            let id = target.span(&span.owner.to_string(), span.first, span.last, span.parent);
            assert_eq!(id, span.id);
        }
        for (&id, item) in &plan.items {
            let owner = item.owner.to_string();
            let fact = Fact::Public {
                id,
                body: item.body.clone(),
            };
            match &item.placement {
                Placement::Positioned { cut, .. } => target.fact(&owner, cut.1, &fact),
                Placement::Pending { order } => {
                    target.write_fact(&owner, None, &fact);
                    target
                        .0
                        .execute(
                            "INSERT INTO queue VALUES (?1,?2,?3)",
                            params![owner, order, id.to_string()],
                        )
                        .unwrap();
                }
                Placement::Withdrawn { at } => {
                    target.write_fact(&owner, None, &fact);
                    target
                        .0
                        .execute(
                            "INSERT INTO withdrawn VALUES (?1,?2)",
                            params![id.to_string(), at],
                        )
                        .unwrap();
                }
            }
        }
        for (&turn_id, &Cut(span, position)) in &plan.ends {
            let owner = plan.spans[(span - 1) as usize].owner.to_string();
            target.fact(
                &owner,
                position,
                &Fact::End(TurnCursor::EndOfTurn { turn_id }),
            );
        }
        for (id, branch) in &plan.branches {
            target
                .0
                .execute(
                    "INSERT INTO branches VALUES (?1,?2,?3,?4,?5,?6,?7)",
                    params![
                        id.to_string(),
                        branch.head.map(|cut| cut.0),
                        branch.head.map(|cut| cut.1),
                        branch.fork.map(|cut| cut.0),
                        branch.fork.map(|cut| cut.1),
                        branch.next_position,
                        branch.next_queue
                    ],
                )
                .unwrap();
        }
        for (id, selected) in &plan.selected {
            target
                .0
                .execute(
                    "INSERT INTO sessions VALUES (?1,?2)",
                    params![id.to_string(), selected.to_string()],
                )
                .unwrap();
        }
        target
    }

    fn branch_cut(&self, branch: &str, fork: bool) -> Option<Cut> {
        let sql = if fork {
            "SELECT fork,fork_pos FROM branches WHERE id=?1"
        } else {
            "SELECT head,head_pos FROM branches WHERE id=?1"
        };
        self.0
            .query_row(sql, [branch], |row| {
                Ok(row
                    .get::<_, Option<i64>>(0)?
                    .zip(row.get::<_, Option<i64>>(1)?)
                    .map(|(span, position)| Cut(span, position)))
            })
            .unwrap()
    }

    fn selected(&self) -> String {
        self.0
            .query_row("SELECT selected FROM sessions", [], |r| r.get(0))
            .unwrap()
    }

    fn span(&self, owner: &str, first: i64, last: i64, parent: Option<Cut>) -> i64 {
        self.0.query_row(
            "INSERT INTO spans(owner,first,last,parent,parent_cut) VALUES (?1,?2,?3,?4,?5) RETURNING id",
            params![owner, first, last, parent.map(|c| c.0), parent.map(|c| c.1)],
            |r| r.get(0),
        ).unwrap()
    }

    fn fact(&self, owner: &str, position: i64, fact: &Fact) {
        self.write_fact(owner, Some(position), fact);
    }

    fn write_fact(&self, owner: &str, position: Option<i64>, fact: &Fact) {
        let item_id = match fact {
            Fact::Public { id, .. } => Some(id.to_string()),
            Fact::End(_) => None,
        };
        self.0
            .execute(
                "INSERT INTO facts VALUES (?1,?2,?3,?4)",
                params![
                    owner,
                    position,
                    serde_json::to_string(fact).unwrap(),
                    item_id
                ],
            )
            .unwrap();
    }

    fn path(&self, head: Option<Cut>) -> Vec<(String, Fact)> {
        let Some(Cut(span, through)) = head else {
            return vec![];
        };
        self.0
            .prepare(
                "WITH RECURSIVE path(span,through) AS (
                 VALUES (?1,?2) UNION ALL
                 SELECT s.parent,s.parent_cut FROM path p JOIN spans s ON s.id=p.span
                 WHERE s.parent IS NOT NULL
             )
             SELECT f.owner,f.body FROM path p JOIN spans s ON s.id=p.span
             JOIN facts f ON f.owner=s.owner AND f.position BETWEEN s.first AND p.through
             WHERE p.through BETWEEN s.first AND s.last ORDER BY f.position",
            )
            .unwrap()
            .query_map(params![span, through], |r| {
                Ok((r.get(0)?, r.get::<_, String>(1)?))
            })
            .unwrap()
            .map(|r| {
                let (owner, body) = r.unwrap();
                (owner, serde_json::from_str(&body).unwrap())
            })
            .collect()
    }
}

fn message(text: &str) -> Fact {
    Fact::Public {
        id: ItemId::new(),
        body: ItemBody::Message {
            source: ash_core::MessageSource::Assistant,
            content: vec![ash_core::MessageContent::Text { text: text.into() }],
            submission: None,
            reply_to: None,
        },
    }
}

fn frozen_db() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    db.execute_batch(super::to_v45::SCHEMA).unwrap();
    db.execute_batch("DROP TABLE bot_schedules").unwrap();
    db.execute_batch(super::to_v46::SCHEMA).unwrap();
    db.pragma_update(None, "user_version", 47).unwrap();
    db
}

#[test]
fn flat_session_span_preserves_nested_cuts_and_branch_local_queues() {
    use ash_core::{
        BranchId, InputMode, MessageSource, QueueOrder, Submission, TurnId, TurnKind, TurnResult,
    };
    use TurnCursor::{EndOfTurn, ThroughItem};

    let mut old = frozen_db();
    let tx = old.transaction().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let [root, middle, first_end, inner, selected] = std::array::from_fn(|_| BranchId::new());
    let [base, empty1, empty2, tail, queued1, queued2, withdrawn_turn] =
        std::array::from_fn(|_| TurnId::new());
    let [i1, i2, i3, suffix] = ["first", "second", "not inherited", "selected suffix"].map(message);
    let item_id = |fact: &Fact| match fact {
        Fact::Public { id, .. } => *id,
        Fact::End(_) => unreachable!(),
    };
    let cut1 = ThroughItem {
        turn_id: base,
        item_id: item_id(&i1),
    };
    let cut2 = ThroughItem {
        turn_id: base,
        item_id: item_id(&i2),
    };
    let e1 = EndOfTurn { turn_id: empty1 };
    let e2 = EndOfTurn { turn_id: empty2 };
    let base_end = EndOfTurn { turn_id: base };
    let tail_end = EndOfTurn { turn_id: tail };
    let session = ash_core::SessionId::new().to_string();
    tx.execute(
        "INSERT INTO projects(id,directory) VALUES ('fixture',?1)",
        [dir.path().to_str().unwrap()],
    )
    .unwrap();
    tx.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES (?1,'fixture',?1,?2,'fixture','{}','2026-01-01','2026-01-01')", params![session, selected.to_string()]).unwrap();
    let branch = |id: BranchId, fork: Option<TurnCursor>, cursor: TurnCursor| {
        tx.execute("INSERT INTO branches(id,session_id,fork,head,request,next_queue) VALUES (?1,?2,?3,?4,'null',2)", params![id.to_string(), session, fork.map(|c| serde_json::to_string(&c).unwrap()), serde_json::to_string(&TurnHead::Fixed { cursor }).unwrap()]).unwrap();
    };
    branch(root, None, base_end);
    branch(middle, Some(cut2), e2);
    branch(first_end, Some(e1), e1);
    branch(inner, Some(cut1), cut1);
    branch(selected, Some(e2), tail_end);

    let turn = |id: TurnId, owner: BranchId, state: TurnState| {
        tx.execute("INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES (?1,?2,?3,'2026-01-01',?4)", params![id.to_string(), session, owner.to_string(), serde_json::to_string(&state).unwrap()]).unwrap();
    };
    let finish = |parent| TurnState::Finished {
        execution: TurnKind::Compaction,
        parent,
        started_at: "2026-01-01".into(),
        finished_at: "2026-01-01".into(),
        result: TurnResult::Interrupted,
        usage: ash_core::Usage::default(),
        consumed_through: None,
    };
    turn(base, root, finish(None));
    turn(empty1, middle, finish(Some(cut2)));
    turn(empty2, middle, finish(Some(e1)));
    turn(tail, selected, finish(Some(e2)));
    let item = |turn: TurnId, pos, fact: &Fact| {
        let Fact::Public { id, body } = fact else {
            unreachable!()
        };
        tx.execute(
            "INSERT INTO items(id,session_id,turn_id,position,body) VALUES (?1,?2,?3,?4,?5)",
            params![
                id.to_string(),
                session,
                turn.to_string(),
                pos,
                serde_json::to_string(body).unwrap()
            ],
        )
        .unwrap();
    };
    item(base, 0, &i1);
    item(base, 4, &i2);
    item(base, 9, &i3);
    item(tail, 0, &suffix);
    let input = |branch, id, text, mode, order, withdrawn: Option<&str>| {
        let Fact::Public {
            id: first_item,
            mut body,
        } = message(text)
        else {
            unreachable!()
        };
        let ItemBody::Message {
            submission, source, ..
        } = &mut body
        else {
            unreachable!()
        };
        *source = MessageSource::User;
        *submission = Some(Submission {
            original_branch_id: branch,
            original_mode: mode,
            queue_order: QueueOrder(order),
            created_at: "2026-01-01".into(),
        });
        let state = match withdrawn {
            Some(at) => TurnState::Withdrawn {
                first_item,
                at: at.into(),
            },
            None => TurnState::Pending { first_item },
        };
        turn(id, branch, state);
        let fact = Fact::Public {
            id: first_item,
            body,
        };
        item(id, 0, &fact);
        fact
    };
    let visible_pending = input(
        selected,
        queued1,
        "selected pending",
        InputMode::Followup,
        1,
        None,
    );
    let hidden_pending = input(middle, queued2, "hidden pending", InputMode::Steer, 1, None);
    let withdrawn_at = "2026-01-02";
    let withdrawn = input(
        inner,
        withdrawn_turn,
        "withdrawn",
        InputMode::Followup,
        1,
        Some(withdrawn_at),
    );
    tx.commit().unwrap();
    super::to_v47::verify_layout(&old).unwrap();
    super::database::validate_integrity(&old).unwrap();

    let plan = build(&old).unwrap();
    // Change the scan order without changing frozen facts or allocation.
    old.pragma_update(None, "reverse_unordered_selects", true)
        .unwrap();
    assert_eq!(build(&old).unwrap(), plan);
    let target = SpanFixture::from_plan(&plan);
    let [root, middle, first_end, inner, selected] =
        [root, middle, first_end, inner, selected].map(|id| id.to_string());
    let facts = [
        (&root, i1),
        (&root, i2),
        (&root, i3),
        (&root, Fact::End(base_end)),
        (&middle, Fact::End(e1)),
        (&middle, Fact::End(e2)),
        (&selected, suffix),
        (&selected, Fact::End(tail_end)),
    ];
    let expected = |indices: &[usize]| {
        indices
            .iter()
            .map(|&i| (facts[i].0.clone(), facts[i].1.clone()))
            .collect::<Vec<_>>()
    };
    for (branch, history, fork) in [
        (&root, &[0, 1, 2, 3][..], &[][..]),
        (&middle, &[0, 1, 4, 5], &[0, 1]),
        (&first_end, &[0, 1, 4], &[0, 1, 4]),
        (&inner, &[0], &[0]),
        (&selected, &[0, 1, 4, 5, 6, 7], &[0, 1, 4, 5]),
    ] {
        assert_eq!(
            decode_path(&old, branch),
            expected(history),
            "legacy branch {branch}"
        );
        assert_eq!(
            target.path(target.branch_cut(branch, false)),
            expected(history),
            "flat branch {branch}"
        );
        assert_eq!(
            target.path(target.branch_cut(branch, true)),
            expected(fork),
            "flat fork {branch}"
        );
    }
    let root_cut = target.branch_cut(&root, false).unwrap();
    let next = plan.branches[&root.parse().unwrap()].next_position;
    assert!(next > root_cut.1);
    target
        .0
        .execute(
            "UPDATE spans SET last=?1 WHERE id=?2",
            params![next, root_cut.0],
        )
        .unwrap();
    target.fact(&root, next, &message("later parent append"));
    let reader_head = target.branch_cut(&selected, false);
    assert_eq!(target.path(reader_head), expected(&[0, 1, 4, 5, 6, 7]));

    let route = target.selected();
    assert_eq!(route, selected);
    let (at, pos, body): (String, Option<i64>, String) = target
        .0
        .query_row(
            "SELECT w.at,f.position,f.body FROM withdrawn w JOIN facts f ON f.item_id=w.item_id",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (
            at.as_str(),
            pos,
            serde_json::from_str::<Fact>(&body).unwrap()
        ),
        (withdrawn_at, None, withdrawn)
    );
    let queue = |owner: &str| {
        target
            .0
            .prepare("SELECT f.body FROM queue q JOIN facts f ON f.item_id=q.item_id AND f.owner=q.owner WHERE q.owner=?1 ORDER BY q.queue_order")
            .unwrap()
            .query_map([owner], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| serde_json::from_str::<Fact>(&r.unwrap()).unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(queue(&route), [visible_pending]);
    assert_eq!(queue(&middle), [hidden_pending]);
    assert!(queue(&inner).is_empty());
    let old_count: i64 = old
        .query_row("SELECT count(*) FROM items", [], |r| r.get(0))
        .unwrap();
    // The only extra identity in the target is the simulated append.
    let new_count: i64 = target
        .0
        .query_row("SELECT count(item_id) FROM facts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(new_count, old_count + 1);
}

#[test]
fn flat_session_planner_rejects_invalid_frozen_history_graphs() {
    use super::flat_session_plan::Error;
    use ash_core::{BranchId, SessionId, TurnId};
    use TurnCursor::EndOfTurn;

    let mut db = frozen_db();
    let tx = db.transaction().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let a = SessionId::new().to_string();
    let b = SessionId::new().to_string();
    let owner = BranchId::new();
    let other = BranchId::new();
    let first = TurnId::new();
    let running = TurnId::new();
    let first_end = EndOfTurn { turn_id: first };
    let running_end = EndOfTurn { turn_id: running };
    let state = |parent, finished| {
        let execution = ash_core::TurnKind::Compaction;
        let started_at = "2026-01-01".to_owned();
        let usage = ash_core::Usage::default();
        let consumed_through = None;
        let state = if finished {
            TurnState::Finished {
                execution,
                parent,
                started_at,
                finished_at: "2026-01-01".into(),
                result: ash_core::TurnResult::Interrupted,
                usage,
                consumed_through,
            }
        } else {
            TurnState::Running {
                execution,
                parent,
                started_at,
                usage,
                consumed_through,
            }
        };
        serde_json::to_string(&state).unwrap()
    };
    tx.execute(
        "INSERT INTO projects(id,directory) VALUES ('fixture',?1)",
        [directory.path().to_str().unwrap()],
    )
    .unwrap();
    for (session, branch) in [(&a, owner), (&b, other)] {
        tx.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES (?1,'fixture',?1,?2,'fixture','{}','2026-01-01','2026-01-01')", params![session, branch.to_string()]).unwrap();
        tx.execute(
            "INSERT INTO branches(id,session_id,request,next_queue) VALUES (?1,?2,'null',1)",
            params![branch.to_string(), session],
        )
        .unwrap();
    }
    for (turn, parent, finished) in [(first, None, true), (running, Some(first_end), false)] {
        tx.execute("INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES (?1,?2,?3,'2026-01-01',?4)", params![turn.to_string(), a, owner.to_string(), state(parent, finished)]).unwrap();
    }
    let set_head = |db: &Connection, branch: BranchId, head: TurnHead| {
        db.execute(
            "UPDATE branches SET head=?1 WHERE id=?2",
            params![serde_json::to_string(&head).unwrap(), branch.to_string()],
        )
        .unwrap();
    };
    let live = || TurnHead::Running { turn_id: running };
    set_head(&tx, owner, live());
    tx.commit().unwrap();
    let plan = build(&db).unwrap();
    let target = SpanFixture::from_plan(&plan);
    assert_eq!(
        target.path(target.branch_cut(&owner.to_string(), false)),
        [(owner.to_string(), Fact::End(first_end))]
    );
    assert!(!plan.ends.contains_key(&running)); // No fabricated terminal marker for a running Turn.
    let floor = ash_core::ProviderBoundary::ThroughTurn { turn_id: running };
    db.execute(
        "UPDATE branches SET provider_floor=?1 WHERE id=?2",
        params![serde_json::to_string(&floor).unwrap(), owner.to_string()],
    )
    .unwrap();
    let plan = build(&db).unwrap();
    assert_eq!(
        plan.branches[&owner].provider_floor,
        Some(super::flat_session_plan::ProviderFloor::Running {
            turn: running,
            through: plan.ends.get(&first).copied()
        })
    );
    db.execute(
        "UPDATE branches SET provider_floor=NULL WHERE id=?1",
        [owner.to_string()],
    )
    .unwrap();

    set_head(
        &db,
        owner,
        TurnHead::Fixed {
            cursor: running_end,
        },
    );
    assert!(matches!(build(&db), Err(Error::Cut(cursor)) if cursor == running_end));
    set_head(&db, owner, live());

    // A cycle can pass foreign-key checks, which only establish existence.
    db.execute(
        "UPDATE turns SET state=?1 WHERE id=?2",
        params![state(Some(running_end), true), first.to_string()],
    )
    .unwrap();
    super::database::validate_integrity(&db).unwrap();
    assert!(matches!(build(&db), Err(Error::Turn(id)) if id == first || id == running));
    db.execute(
        "UPDATE turns SET state=?1 WHERE id=?2",
        params![state(None, true), first.to_string()],
    )
    .unwrap();

    // Simulate a damaged source written without FK enforcement, not a legal v47 path.
    db.pragma_update(None, "foreign_keys", false).unwrap();
    set_head(&db, other, TurnHead::Fixed { cursor: first_end });
    db.pragma_update(None, "foreign_keys", true).unwrap();
    assert!(matches!(build(&db), Err(Error::Source(_))));
}
