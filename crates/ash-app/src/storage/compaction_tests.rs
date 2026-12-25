use super::*;
use ash_core::{
    ContextRecord, ContextUpdate, InstructionFile, ModelItem, SessionId, ToolCallId, ToolOutput,
};
use serde_json::json;

const AT: &str = "2026-01-01T00:00:00Z";

fn cwd_instruction(body: &str) -> ContextRecord {
    ContextRecord::new(ContextUpdate::Instructions {
        files: vec![InstructionFile {
            path: "/fixture-only/AGENTS.md".into(),
            body: body.into(),
        }],
    })
}

struct Fixture {
    c: Connection,
    scope: BranchScope,
    owner: SessionOwner,
}

impl Fixture {
    fn new() -> Self {
        Self::initialize(Connection::open_in_memory().unwrap())
    }

    fn initialize(mut c: Connection) -> Self {
        c.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        crate::storage::database::initialize(&c).unwrap();
        let scope = BranchScope {
            session_id: SessionId::from(Uuid::from_u128(1)),
            branch_id: BranchId::from(Uuid::from_u128(2)),
        };
        let project = Uuid::from_u128(3).to_string();
        let tx = c.transaction().unwrap();
        tx.execute(
            "INSERT INTO projects(id,directory) VALUES (?1,'/fixture-only')",
            [&project],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at,usage)
             VALUES (?1,?2,?1,?3,'fixture','{}',?4,?4,?5)",
            params![scope.session_id.to_string(), project, scope.branch_id.to_string(), AT, serde_json::to_string(&Usage::default()).unwrap()],
        ).unwrap();
        tx.execute(
            "INSERT INTO session_workspaces(session_id,project_id) VALUES (?1,?2)",
            params![scope.session_id.to_string(), project],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO branches(id,session_id) VALUES (?1,?2)",
            params![scope.branch_id.to_string(), scope.session_id.to_string()],
        )
        .unwrap();
        tx.commit().unwrap();
        let owner = SessionOwner::load(&mut c, scope).unwrap();
        Self { c, scope, owner }
    }

    fn claim(&mut self, question: &str) -> (ExecutionId, Position, ModelContext) {
        let item = ItemId::new();
        self.owner
            .send_text(&mut self.c, self.scope, item, InputMode::Followup, question)
            .unwrap();
        let (execution, claim, input, prefix) = self
            .owner
            .start_execution(&mut self.c, self.scope, item)
            .unwrap();
        assert_eq!(input, Input::user(question));
        (execution, claim.position, prefix)
    }

    fn context(
        &mut self,
        execution: ExecutionId,
        input: Position,
        update: ContextRecord,
    ) -> Result<()> {
        self.owner.confirm_initial_context(
            &mut self.c,
            execution,
            input,
            ItemId::new(),
            super::context::Effect::updates(vec![update]),
        )
    }

    fn accept(&mut self, execution: ExecutionId, position: Position) {
        self.owner
            .accept_engine_input(&mut self.c, execution, position)
            .unwrap();
    }

    fn answer(&mut self, execution: ExecutionId, answer: &str) -> ItemId {
        let item = ItemId::new();
        self.owner
            .start_assistant_text(&mut self.c, execution, item, answer)
            .unwrap();
        self.owner
            .settle_assistant_text(&mut self.c, execution, item, answer.len())
            .unwrap();
        item
    }

    fn close(&mut self, execution: ExecutionId) {
        self.owner
            .finish(&mut self.c, execution, ExecutionOutcome::Done)
            .unwrap();
    }

    fn text(&mut self, question: &str, answer: &str) -> ItemId {
        let (execution, pos, _) = self.claim(question);
        self.accept(execution, pos);
        let item = self.answer(execution, answer);
        self.close(execution);
        item
    }

    fn start(&mut self) -> Result<ManualCompact> {
        self.owner
            .start_compaction(&mut self.c, self.scope, ModelId::new("fixture/model"))
    }

    fn settle(&mut self, request: ManualCompact, completion: Completion) -> SummaryPhase {
        self.owner
            .finish_compaction(&mut self.c, request.execution, completion, Usage::default())
            .unwrap()
    }

    fn selected_cut(&self) -> (Cut, Position) {
        let b = branch(&self.c, self.scope).unwrap();
        (b.head.unwrap(), b.history_head.unwrap())
    }

    fn replay(&self, cut: Cut) -> ModelContext {
        model_history::project(&self.c, self.scope, Some(cut), &Input { content: vec![] }).unwrap()
    }

    fn summary(&self) -> Body {
        let mut stmt = self
            .c
            .prepare("SELECT body FROM items WHERE kind='summary' ORDER BY position DESC LIMIT 1")
            .unwrap();
        let mut rows = stmt.query([]).unwrap();
        read_body(rows.next().unwrap().unwrap(), 0).unwrap()
    }
}

#[test]
fn repeated_compaction_keeps_both_exact_cuts_and_summarizes_new_history() {
    let mut fixture = Fixture::new();
    let first_answer = fixture.text("original prompt", "original answer");
    let (first_cut, first_through) = fixture.selected_cut();
    let first = fixture.start().unwrap();
    assert_eq!(first.plan.prefix.history().len(), 1);
    assert_eq!(
        fixture.settle(first, Completion::Finished("first handoff".into())),
        SummaryPhase::Finished
    );
    assert!(
        matches!(fixture.summary(), Body::Finished { covered, through, .. } if covered == first_cut && through == first_through)
    );
    assert!(matches!(
        fixture.start(),
        Err(AshError::App(AppError::Forbidden))
    ));

    fixture.text("second prompt", "second answer");
    let (second_cut, second_through) = fixture.selected_cut();
    let second = fixture.start().unwrap();
    let prefix = &second.plan.prefix;
    assert_eq!(prefix.summary(), Some("first handoff"));
    assert_eq!(prefix.history().len(), 1);
    let prompt = prefix.compact_prompt().unwrap().unwrap();
    assert!(prompt.contains("first handoff") && prompt.contains("second answer"));
    assert!(!prompt.contains("original answer"));
    assert_eq!(
        fixture.settle(second, Completion::Finished("second handoff".into())),
        SummaryPhase::Finished
    );
    assert!(
        matches!(fixture.summary(), Body::Finished { covered, through, .. } if covered == second_cut && through == second_through)
    );
    let newest = fixture.replay(fixture.selected_cut().0);
    assert_eq!(newest.summary(), Some("second handoff"));
    assert!(newest.history().is_empty());
    assert!(fixture
        .replay(first_cut)
        .compact_prompt()
        .unwrap()
        .unwrap()
        .contains("original answer"));
    assert_eq!(fixture.replay(second_cut).summary(), Some("first handoff"));
    let body: String = fixture
        .c
        .query_row(
            "SELECT body FROM items WHERE id=?1",
            [first_answer.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["text"],
        "original answer"
    );
}

fn fixture_skill(description: &str) -> ContextRecord {
    ContextRecord::new(ContextUpdate::SkillCatalog {
        entries: vec![ash_core::SkillEntry {
            name: "fixture-skill".into(),
            description: description.into(),
            tools: vec![],
        }],
    })
}

#[test]
fn private_initial_baseline_and_batched_updates_survive_restart_and_compaction() {
    use super::context::Effect;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.sqlite3");
    let mut fixture = Fixture::initialize(Connection::open(&path).unwrap());
    let original = fixture_skill("old private catalog");
    let edited = fixture_skill("new private catalog");
    let cwd = cwd_instruction("workspace marker");
    let (execution, input, _) = fixture.claim("first");
    let baseline = ItemId::new();
    let system = ash_core::render_system(std::slice::from_ref(&original));
    fixture
        .owner
        .confirm_initial_context(
            &mut fixture.c,
            execution,
            input,
            baseline,
            Effect::Baseline {
                values: vec![original.clone()],
                system: system.clone(),
            },
        )
        .unwrap();
    assert_eq!(
        fixture.selected_cut().1,
        input,
        "a private baseline cannot move the public head"
    );
    let (visibility, preview, encoded): (String, Option<String>, String) = fixture
        .c
        .query_row(
            "SELECT visibility,preview,body FROM items WHERE id=?1",
            [baseline.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!((visibility.as_str(), preview), ("private", None));
    let body: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(
        body["at"],
        json!({"kind":"initial","claimed_position": input.to_string()})
    );
    assert_eq!(body["effect"]["kind"], "baseline");
    fixture
        .owner
        .confirm_initial_context(
            &mut fixture.c,
            execution,
            input,
            ItemId::new(),
            Effect::updates(vec![edited.clone(), cwd.clone()]),
        )
        .unwrap();
    let preview: String = fixture
        .c
        .query_row(
            "SELECT preview FROM items WHERE kind='context' AND visibility='public'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&preview).unwrap(),
        json!(["instructions_updated", "skills_updated"])
    );
    fixture.accept(execution, input);
    assert!(matches!(
        fixture.context(execution, input, cwd.clone()),
        Err(AshError::App(AppError::Conflict))
    ));
    fixture.answer(execution, "first answer");
    fixture.close(execution);
    let scope = fixture.scope;
    drop(fixture);
    let mut c = Connection::open(&path).unwrap();
    crate::storage::database::verify_layout(&c).unwrap();
    let owner = SessionOwner::recover(&mut c, scope).unwrap();
    let mut fixture = Fixture { c, scope, owner };
    let replayed = fixture.replay(fixture.selected_cut().0);
    assert_eq!(replayed.system(), Some(system.as_str()));
    assert_eq!(
        replayed.context_updates(),
        vec![original, edited.clone(), cwd.clone()]
    );
    let request = fixture.start().unwrap();
    fixture.settle(request, Completion::Finished("rebase".into()));
    let rebased = fixture.replay(fixture.selected_cut().0);
    assert_eq!(rebased.summary(), Some("rebase"));
    assert_eq!(
        rebased.effective_context().into_updates(),
        [&edited, &cwd]
            .into_iter()
            .collect::<ash_core::EffectiveContext>()
            .into_updates()
    );
    assert!(rebased.history().is_empty());
}

#[test]
fn large_initial_context_survives_acceptance_and_replay() {
    let mut fixture = Fixture::new();
    let (execution, input, _) = fixture.claim("large context");
    let record = fixture_skill(&"x".repeat(600 * 1024));
    fixture.context(execution, input, record.clone()).unwrap();
    fixture.accept(execution, input);
    fixture.answer(execution, "answer");
    fixture.close(execution);
    let (_, _, prefix) = fixture.claim("next");
    assert_eq!(prefix.context_updates(), vec![record]);
}

#[test]
fn unaccepted_private_baseline_is_discarded_by_restart_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.sqlite3");
    let mut fixture = Fixture::initialize(Connection::open(&path).unwrap());
    let (execution, input, _) = fixture.claim("pending");
    let values = vec![fixture_skill("must not enter the next request")];
    let system = ash_core::render_system(&values);
    fixture
        .owner
        .confirm_initial_context(
            &mut fixture.c,
            execution,
            input,
            ItemId::new(),
            super::context::Effect::Baseline { values, system },
        )
        .unwrap();
    let scope = fixture.scope;
    drop(fixture);
    let mut c = Connection::open(&path).unwrap();
    let owner = SessionOwner::recover(&mut c, scope).unwrap();
    let mut fixture = Fixture { c, scope, owner };
    let (_, _, prefix) = fixture.claim("next");
    assert!(prefix.baseline().is_none());
    assert!(prefix.context_updates().is_empty());
}

#[test]
fn compaction_rebases_trusted_context_and_uses_complete_tool_results() {
    let mut fixture = Fixture::new();
    let (execution, pos, _) = fixture.claim("add two pairs");
    let update = cwd_instruction("fixture-only instructions");
    fixture.context(execution, pos, update.clone()).unwrap();
    fixture.accept(execution, pos);
    let results = [(1, 2, "3"), (4, 5, "9")].map(|(a, b, output)| {
        let item = ItemId::new();
        fixture
            .owner
            .start_tool(
                &mut fixture.c,
                execution,
                crate::session::ToolStart {
                    id: item,
                    parent_tool_id: None,
                    call_id: ToolCallId::from_provider(format!("call-{a}")),
                    name: "add".into(),
                    preview: "".into(),
                },
            )
            .unwrap();
        fixture
            .owner
            .run_tool(execution, item, json!({"a": a, "b": b}))
            .unwrap();
        CompletedTool::success(item, ToolOutput::from(output.to_owned()))
    });
    fixture
        .owner
        .confirm_tools(&mut fixture.c, execution, &results)
        .unwrap();
    fixture.answer(execution, "the sums are 3 and 9");
    fixture.close(execution);
    let (before, _) = fixture.selected_cut();
    let request = fixture.start().unwrap();
    let [(_, output)] = request.plan.prefix.history() else {
        panic!("expected one complete exchange")
    };
    assert!(
        matches!(output.as_slice(), [ctx, first, second, batch_end, reply, end]
        if matches!(ctx.as_ref(), ModelItem::Context(record) if record == &update)
            && matches!(first.as_ref(), ModelItem::ToolCall(call) if call.id.as_str() == "call-1" && call.result.as_ref().unwrap().text == "3")
            && matches!(second.as_ref(), ModelItem::ToolCall(call) if call.id.as_str() == "call-4" && call.result.as_ref().unwrap().text == "9")
            && matches!(batch_end.as_ref(), ModelItem::ResponseEnd)
            && matches!(reply.as_ref(), ModelItem::Text(text) if text == "the sums are 3 and 9")
            && matches!(end.as_ref(), ModelItem::ResponseEnd))
    );
    let prompt = request.plan.prefix.compact_prompt().unwrap().unwrap();
    assert!(prompt.contains("call-1") && prompt.contains("call-4"));
    assert!(!prompt.contains("fixture-only instructions"));
    let expected = ash_core::render_system(std::slice::from_ref(&update));
    assert_eq!(
        fixture.settle(request, Completion::Finished("handoff".to_owned())),
        SummaryPhase::Finished
    );
    let after = fixture.replay(fixture.selected_cut().0);
    assert_eq!(after.summary(), Some("handoff"));
    assert_eq!(after.baseline(), Some(std::slice::from_ref(&update)));
    assert_eq!(after.system(), Some(expected.as_str()));
    assert!(after.history().is_empty());
    assert_eq!(fixture.replay(before).context_updates(), vec![update]);
}

#[test]
fn cwd_instructions_replay_updates_and_revocation_over_a_compacted_baseline() {
    let mut fixture = Fixture::new();
    let original = cwd_instruction(&"x".repeat(16 * 1024));
    let edited = cwd_instruction("edited instructions");
    let revoked = ContextRecord::new(ContextUpdate::Instructions { files: vec![] });
    let finish_with = |fixture: &mut Fixture, record: &ContextRecord| {
        let (execution, pos, _) = fixture.claim("fixture input");
        let foreign = ContextRecord::new(ContextUpdate::Instructions {
            files: vec![InstructionFile {
                path: "/different-cwd/AGENTS.md".into(),
                body: "not our cwd".into(),
            }],
        });
        assert!(matches!(
            fixture.context(execution, pos, foreign),
            Err(AshError::App(AppError::Forbidden))
        ));
        fixture.context(execution, pos, record.clone()).unwrap();
        fixture.accept(execution, pos);
        fixture.answer(execution, "fixture reply");
        fixture.close(execution);
    };
    finish_with(&mut fixture, &original);
    let compact = fixture.start().unwrap();
    fixture.settle(compact, Completion::Finished("first handoff".into()));
    finish_with(&mut fixture, &edited);
    finish_with(&mut fixture, &revoked);
    let replayed = fixture.replay(fixture.selected_cut().0);
    assert_eq!(replayed.summary(), Some("first handoff"));
    assert_eq!(replayed.baseline(), Some(std::slice::from_ref(&original)));
    let updates: Vec<_> = replayed
        .history()
        .iter()
        .flat_map(|(_, output)| output)
        .filter_map(|atom| match atom.as_ref() {
            ModelItem::Context(record) => Some(record),
            _ => None,
        })
        .collect();
    assert_eq!(updates, [&edited, &revoked]);
    assert!(
        !ash_core::render_system(&replayed.effective_context().into_updates())
            .contains("edited instructions")
    );
    let compact = fixture.start().unwrap();
    fixture.settle(compact, Completion::Finished("second handoff".into()));
    let rebased = fixture.replay(fixture.selected_cut().0);
    assert_eq!(rebased.summary(), Some("second handoff"));
    assert_eq!(
        rebased.system(),
        Some(ash_core::render_system(&[]).as_str())
    );
    assert!(rebased.history().is_empty());
}

#[test]
fn unaccepted_cwd_observation_does_not_poison_replay_after_a_failed_close() {
    for outcome in [ExecutionOutcome::Cancelled, ExecutionOutcome::Interrupted] {
        let mut fixture = Fixture::new();
        let (execution, input, _) = fixture.claim("unaccepted fixture input");
        let snapshot = ContextRecord::new(ContextUpdate::Instructions { files: vec![] });
        fixture.context(execution, input, snapshot).unwrap();
        let cut = fixture.selected_cut().0;
        assert!(matches!(
            model_history::project(&fixture.c, fixture.scope, Some(cut), &Input::user("next")),
            Err(AshError::App(AppError::Forbidden))
        ));
        fixture
            .owner
            .finish(&mut fixture.c, execution, outcome)
            .unwrap();
        let (_, _, next) = fixture.claim("next");
        assert!(next.history().is_empty());
        assert!(next.baseline().is_none());
        assert!(next.context_updates().is_empty());
    }
}

#[test]
fn replay_uses_the_latest_manual_summary_after_more_than_two_thousand_rows() {
    let mut fixture = Fixture::new();
    for batch in 0..3 {
        for exchange in 0..171 {
            fixture.text(&format!("question-{batch}-{exchange}"), "a short answer");
        }
        let request = fixture.start().unwrap();
        fixture.settle(request, Completion::Finished(format!("checkpoint-{batch}")));
        let prefix = fixture.replay(fixture.selected_cut().0);
        assert_eq!(
            prefix.summary(),
            Some(format!("checkpoint-{batch}").as_str())
        );
        assert!(prefix.history().is_empty());
    }
    let rows: i64 = fixture
        .c
        .query_row(
            "SELECT (SELECT count(*) FROM items WHERE position IS NOT NULL) +
                    (SELECT count(*) FROM branch_marks)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(rows > 2048);
    fixture.text("after checkpoint", "latest answer");
    let prefix = fixture.replay(fixture.selected_cut().0);
    assert_eq!(prefix.summary(), Some("checkpoint-2"));
    assert_eq!(prefix.history().len(), 1);
}

#[test]
fn checkpoint_rejects_a_through_before_the_last_covered_item() {
    let mut fixture = Fixture::new();
    fixture.text("first question", "first answer");
    let earlier = fixture.selected_cut().1;
    fixture.text("second question", "second answer");
    let request = fixture.start().unwrap();
    fixture.settle(request, Completion::Finished("handoff".into()));
    let cut = fixture.selected_cut().0;

    fixture
        .c
        .set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER,
            false,
        )
        .unwrap();
    assert_eq!(
        fixture
            .c
            .execute(
                "UPDATE items SET body=json_set(body, '$.through', json(?1)) WHERE kind='summary'",
                [serde_json::to_string(&earlier).unwrap()],
            )
            .unwrap(),
        1
    );
    assert!(matches!(
        model_history::project(&fixture.c, fixture.scope, Some(cut), &Input::user("next")),
        Err(AshError::App(AppError::Forbidden))
    ));
}

#[test]
fn a_clean_exchange_after_failure_can_be_compacted() {
    let mut fixture = Fixture::new();
    fixture.text("before failure", "stable answer");
    let (execution, position, _) = fixture.claim("failed request");
    fixture.accept(execution, position);
    fixture
        .owner
        .finish(
            &mut fixture.c,
            execution,
            ExecutionOutcome::Failed(crate::session_publication::ErrorInfo::ExecutionFailed),
        )
        .unwrap();
    fixture.text("after failure", "clean answer");
    let request = fixture.start().unwrap();
    assert_eq!(
        fixture.settle(request, Completion::Finished("clean checkpoint".into())),
        SummaryPhase::Finished
    );
}

#[test]
fn replay_with_an_earlier_image_exchange_can_compact_without_sending_image_bytes() {
    let mut fixture = Fixture::new();
    let item = ItemId::new();
    let input = Input {
        content: vec![ash_core::Content::Image {
            media_type: "image/png".into(),
            data: std::sync::Arc::from([137, 80, 78, 71, 13, 10, 26, 10]),
        }],
    };
    fixture
        .owner
        .send(
            &mut fixture.c,
            fixture.scope,
            item,
            &input,
            InputMode::Followup,
        )
        .unwrap();
    let (execution, claimed, loaded, _) = fixture
        .owner
        .start_execution(&mut fixture.c, fixture.scope, item)
        .unwrap();
    assert_eq!(loaded, input);
    fixture.accept(execution, claimed.position);
    fixture.answer(execution, "first response");
    fixture.close(execution);
    fixture.text("follow up", "second response");
    let request = fixture.start().unwrap();
    let prompt = request.plan.prefix.compact_prompt().unwrap().unwrap();
    let rendered: serde_json::Value = serde_json::from_str(&prompt).unwrap();
    assert_eq!(
        rendered["history"][0]["input"],
        serde_json::to_value(Input::user("[Image omitted from summary: image/png]")).unwrap()
    );
    fixture.settle(request, Completion::Finished("image discussed".into()));
    let replayed = fixture.replay(fixture.selected_cut().0);
    assert_eq!(replayed.summary(), Some("image discussed"));
    assert!(replayed.history().is_empty());
}

#[test]
fn provider_floor_keeps_public_replay_and_compaction_but_unknown_effect_blocks_compaction() {
    let mut fixture = Fixture::new();
    fixture.text("normal input", "normal answer");
    fixture
        .c
        .execute(
            "UPDATE branches SET provider_floor=head_position WHERE id=?1",
            [fixture.scope.branch_id.to_string()],
        )
        .unwrap();
    let replayed = fixture.replay(fixture.selected_cut().0);
    assert_eq!(replayed.history().len(), 1);
    let request = fixture.start().unwrap();
    fixture.settle(request, Completion::Finished("floor checkpoint".into()));

    let (execution, position, _) = fixture.claim("after unknown effect");
    fixture.accept(execution, position);
    fixture
        .owner
        .finish(
            &mut fixture.c,
            execution,
            ExecutionOutcome::Failed(crate::session_publication::ErrorInfo::ExecutionFailed),
        )
        .unwrap();
    fixture.c.execute(
        "INSERT INTO items(id,session_id,branch_id,kind,visibility,body) VALUES (?1,?2,?3,'tool','private','null')",
        params![ItemId::new().to_string(), fixture.scope.session_id.to_string(), fixture.scope.branch_id.to_string()],
    ).unwrap();
    fixture.text("after the failed tool", "a clean answer");
    let replayed = fixture.replay(fixture.selected_cut().0);
    assert!(replayed.summary().is_some());
    assert!(matches!(
        fixture.start(),
        Err(AshError::App(AppError::Forbidden))
    ));
}

#[test]
fn failed_or_cancelled_summary_keeps_prefix_and_can_retry() {
    let mut fixture = Fixture::new();
    fixture.text("original prompt", "original answer");
    let original = fixture.replay(fixture.selected_cut().0);
    for (completion, phase) in [
        (Completion::Failed, SummaryPhase::Failed),
        (Completion::Cancelled, SummaryPhase::Cancelled),
    ] {
        let request = fixture.start().unwrap();
        assert_eq!(request.plan.prefix, original);
        assert_eq!(fixture.settle(request, completion), phase);
        assert_eq!(fixture.replay(fixture.selected_cut().0), original);
    }
    let request = fixture.start().unwrap();
    fixture.owner.stop_claims(request.execution).unwrap();
    assert_eq!(
        fixture.settle(request, Completion::Finished("late handoff".into())),
        SummaryPhase::Failed
    );
    assert_eq!(fixture.replay(fixture.selected_cut().0), original);
    let retry = fixture.start().unwrap();
    assert_eq!(
        fixture.settle(retry, Completion::Finished("handoff".into())),
        SummaryPhase::Finished
    );
    assert_eq!(
        fixture.replay(fixture.selected_cut().0).summary(),
        Some("handoff")
    );
}

#[test]
fn compaction_rejects_incomplete_output_even_after_a_confirmed_answer() {
    let mut fixture = Fixture::new();
    let (execution, pos, _) = fixture.claim("question");
    fixture.accept(execution, pos);
    let partial = ItemId::new();
    let text = "incomplete attempt";
    fixture
        .owner
        .start_assistant_text(&mut fixture.c, execution, partial, text)
        .unwrap();
    fixture
        .owner
        .settle_attempt(&mut fixture.c, execution, partial, text.len())
        .unwrap();
    fixture.answer(execution, "confirmed answer");
    fixture.close(execution);

    let replayed = fixture.replay(fixture.selected_cut().0);
    let prompt = replayed.compact_prompt().unwrap().unwrap();
    assert!(prompt.contains("confirmed answer"));
    assert!(!prompt.contains(text));
    assert!(matches!(
        fixture.start(),
        Err(AshError::App(AppError::Forbidden))
    ));
}

#[test]
fn compaction_rejects_a_closed_tool_batch_with_a_missing_member() {
    let mut fixture = Fixture::new();
    let (execution, pos, _) = fixture.claim("add two pairs");
    fixture.accept(execution, pos);
    let results = [(1, 2, "3"), (4, 5, "9")].map(|(a, b, output)| {
        let item = ItemId::new();
        fixture
            .owner
            .start_tool(
                &mut fixture.c,
                execution,
                crate::session::ToolStart {
                    id: item,
                    parent_tool_id: None,
                    call_id: ToolCallId::from_provider(format!("call-{a}")),
                    name: "add".into(),
                    preview: "".into(),
                },
            )
            .unwrap();
        fixture
            .owner
            .run_tool(execution, item, json!({"a": a, "b": b}))
            .unwrap();
        CompletedTool::success(item, ToolOutput::from(output.to_owned()))
    });
    fixture
        .owner
        .confirm_tools(&mut fixture.c, execution, &results)
        .unwrap();
    fixture.answer(execution, "the sums are 3 and 9");
    fixture.close(execution);

    // Simulate an absent row without modifying any surviving confirmed Item.
    assert_eq!(
        fixture
            .c
            .execute("DELETE FROM items WHERE id=?1", [results[1].id.to_string()])
            .unwrap(),
        1
    );
    assert!(matches!(
        fixture.start(),
        Err(AshError::App(AppError::Forbidden))
    ));
    assert!(branch(&fixture.c, fixture.scope)
        .unwrap()
        .execution
        .is_none());
    assert_eq!(
        fixture
            .c
            .query_row("SELECT count(*) FROM items WHERE kind='summary'", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

fn live_boundary(fixture: &mut Fixture) -> (ExecutionId, Cut, Position) {
    let (execution, input, _) = fixture.claim("tool work");
    fixture.accept(execution, input);
    let id = ItemId::new();
    fixture
        .owner
        .start_tool(
            &mut fixture.c,
            execution,
            crate::session::ToolStart {
                id,
                parent_tool_id: None,
                call_id: ToolCallId::from_provider("live-tool"),
                name: "add".into(),
                preview: "".into(),
            },
        )
        .unwrap();
    fixture
        .owner
        .run_tool(execution, id, json!({"a":1,"b":2}))
        .unwrap();
    fixture
        .owner
        .confirm_tools(
            &mut fixture.c,
            execution,
            &[CompletedTool::success(id, ToolOutput::from("3"))],
        )
        .unwrap();
    let (cut, through) = fixture.selected_cut();
    (execution, cut, through)
}

fn inject(fixture: &mut Fixture, execution: ExecutionId) -> ItemId {
    let id = ItemId::new();
    fixture
        .owner
        .send_text(
            &mut fixture.c,
            fixture.scope,
            id,
            InputMode::Inject,
            "inbox message",
        )
        .unwrap();
    let reserved = fixture
        .owner
        .reserve_inbox(&fixture.c, execution)
        .unwrap()
        .unwrap();
    assert_eq!(reserved.inputs[0].id, id);
    id
}

#[test]
fn inbox_context_reset_is_ordered_after_the_receipt_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.sqlite3");
    let mut fixture = Fixture::initialize(Connection::open(&path).unwrap());
    fixture
        .c
        .execute(
            "UPDATE sessions SET config=?1",
            [r#"{"model":"fixture/model"}"#],
        )
        .unwrap();
    let (execution, input, _) = fixture.claim("first input");
    fixture.accept(execution, input);
    fixture
        .owner
        .start_assistant_text(&mut fixture.c, execution, ItemId::new(), "first response")
        .unwrap();
    fixture
        .owner
        .confirm_response(
            &mut fixture.c,
            execution,
            &[],
            ProviderResponse {
                usage_delta: Default::default(),
                id: ItemId::new(),
                atoms: vec![ProviderAtom {
                    after: 1,
                    data: ash_core::ProviderData {
                        route: "fixture/model".into(),
                        protocol: "fixture".into(),
                        model: "model".into(),
                        tools_hash: None,
                        data: json!({"private":"prior continuation"}),
                    },
                }],
                reset: false,
                ends_response: true,
                budget: None,
            },
        )
        .unwrap();
    let saved_provider: String = fixture
        .c
        .query_row(
            "SELECT provider FROM items WHERE kind='provider_response'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(saved_provider.contains("prior continuation"));

    let inbox = inject(&mut fixture, execution);
    let update = fixture_skill("post-receipt private context");
    let context_item = ItemId::new();
    fixture
        .owner
        .accept_inbox(
            &mut fixture.c,
            execution,
            &[inbox],
            Some(super::context::UpdateBatch {
                id: context_item,
                records: vec![update.clone()],
                reset_continuation: true,
            }),
        )
        .unwrap();
    let (mark, position, raw, preview): (i64, i64, String, String) = fixture
        .c
        .query_row(
            "SELECT m.position,i.position,i.body,i.preview FROM branch_marks m JOIN items i
           ON m.branch_id=i.branch_id WHERE m.kind='inputs_received' AND i.id=?1",
            [context_item.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(position, mark + 1);
    let raw: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        raw["at"],
        json!({"kind":"inbox","received_mark_position":mark.to_string()})
    );
    assert_eq!(raw["effect"]["reset_continuation"], true);
    assert!(!preview.contains("post-receipt private context"));
    fixture.answer(execution, "final response");
    fixture.close(execution);
    let scope = fixture.scope;
    drop(fixture);
    let mut c = Connection::open(&path).unwrap();
    crate::storage::database::verify_layout(&c).unwrap();
    let owner = SessionOwner::recover(&mut c, scope).unwrap();
    let mut fixture = Fixture { c, scope, owner };
    let replay = fixture.replay(fixture.selected_cut().0);
    let [(_, output)] = replay.history() else {
        panic!("expected exactly one accepted exchange")
    };
    assert!(matches!(output.as_slice(), [a,b,c,d,e,f,g]
        if matches!(a.as_ref(), ModelItem::Text(text) if text == "first response")
        && matches!(b.as_ref(), ModelItem::ResponseEnd)
        && matches!(c.as_ref(), ModelItem::Input(input) if input.text() == "inbox message")
        && matches!(d.as_ref(), ModelItem::Context(record) if record == &update)
        && matches!(e.as_ref(), ModelItem::ContinuationReset)
        && matches!(f.as_ref(), ModelItem::Text(text) if text == "final response")
        && matches!(g.as_ref(), ModelItem::ResponseEnd)));
    let compact = fixture.start().unwrap();
    fixture.settle(compact, Completion::Finished("rebase".into()));
    let rebased = fixture.replay(fixture.selected_cut().0);
    assert_eq!(rebased.baseline(), Some(std::slice::from_ref(&update)));
}

#[test]
fn rejected_response_rolls_back_as_a_batch_and_replays_after_restart() {
    use super::context::UpdateBatch;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.sqlite3");
    let mut fixture = Fixture::initialize(Connection::open(&path).unwrap());
    let (execution, input, _) = fixture.claim("tool proposal");
    fixture.accept(execution, input);
    let ids = [ItemId::new(), ItemId::new()];
    for (index, id) in ids.iter().copied().enumerate() {
        fixture
            .owner
            .start_tool(
                &mut fixture.c,
                execution,
                crate::session::ToolStart {
                    id,
                    parent_tool_id: None,
                    call_id: ToolCallId::from_provider(format!("never-run-{index}")),
                    name: "add".into(),
                    preview: "".into(),
                },
            )
            .unwrap();
    }
    let proposed = [
        (ids[0], json!({"a":1,"b":2})),
        (ids[1], json!({"a":3,"b":4})),
    ];
    let before = fixture.selected_cut();
    let duplicate = UpdateBatch {
        id: ItemId::new(),
        records: vec![fixture_skill("first"), fixture_skill("duplicate")],
        reset_continuation: true,
    };
    assert!(matches!(
        fixture.owner.confirm_rejected_response(
            &mut fixture.c,
            execution,
            &proposed,
            test_response(),
            duplicate
        ),
        Err(AshError::App(AppError::Forbidden))
    ));
    assert!(fixture.selected_cut() == before);
    assert_eq!(fixture.c.query_row("SELECT count(*) FROM items WHERE kind='provider_response' OR (kind='tool' AND visibility='public')", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
    let record = fixture_skill("fixture skill catalogue changed");
    fixture
        .owner
        .confirm_rejected_response(
            &mut fixture.c,
            execution,
            &proposed,
            test_response(),
            UpdateBatch {
                id: ItemId::new(),
                records: vec![record.clone()],
                reset_continuation: true,
            },
        )
        .unwrap();
    assert_eq!(fixture.c.query_row("SELECT count(*) FROM items WHERE kind='tool' AND visibility='public' AND tool_receipt IS NULL", [], |row| row.get::<_, i64>(0)).unwrap(), 2);
    fixture.answer(execution, "accepted answer after reconsidering");
    fixture.close(execution);
    let scope = fixture.scope;
    drop(fixture);
    let mut c = Connection::open(&path).unwrap();
    crate::storage::database::verify_layout(&c).unwrap();
    let owner = SessionOwner::recover(&mut c, scope).unwrap();
    let fixture = Fixture { c, scope, owner };
    let replay = fixture.replay(fixture.selected_cut().0);
    let [(_, output)] = replay.history() else {
        panic!("expected one run")
    };
    assert!(
        matches!(output.as_slice(), [a,b,end,ctx,reset,answer,finish]
        if [a,b].iter().all(|part| part.tool_call().is_some_and(|tool| tool.result.as_ref().unwrap_err() == ash_agent::engine::TOOL_CONTEXT_CHANGED))
        && matches!(end.as_ref(), ModelItem::ResponseEnd)
        && matches!(ctx.as_ref(), ModelItem::Context(saved) if saved == &record)
        && matches!(reset.as_ref(), ModelItem::ContinuationReset)
        && matches!(answer.as_ref(), ModelItem::Text(_))
        && matches!(finish.as_ref(), ModelItem::ResponseEnd))
    );
}

#[test]
fn standalone_observation_and_reset_only_inbox_preserve_a_private_reset() {
    use super::context::UpdateBatch;
    let mut fixture = Fixture::new();
    let (execution, input, _) = fixture.claim("first");
    fixture.accept(execution, input);
    let record = fixture_skill("standalone observation");
    fixture
        .owner
        .confirm_standalone_context(
            &mut fixture.c,
            execution,
            UpdateBatch {
                id: ItemId::new(),
                records: vec![record.clone()],
                reset_continuation: false,
            },
        )
        .unwrap();
    let inbox = inject(&mut fixture, execution);
    let reset = ItemId::new();
    fixture
        .owner
        .accept_inbox(
            &mut fixture.c,
            execution,
            &[inbox],
            Some(UpdateBatch {
                id: reset,
                records: vec![],
                reset_continuation: true,
            }),
        )
        .unwrap();
    let (visibility, preview): (String, Option<String>) = fixture
        .c
        .query_row(
            "SELECT visibility,preview FROM items WHERE id=?1",
            [reset.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((visibility.as_str(), preview), ("private", None));
    fixture.answer(execution, "answer");
    fixture.close(execution);
    let replay = fixture.replay(fixture.selected_cut().0);
    assert!(
        matches!(replay.history()[0].1.as_slice(), [ctx,received,reset,answer,finish]
        if matches!(ctx.as_ref(), ModelItem::Context(saved) if saved == &record)
        && matches!(received.as_ref(), ModelItem::Input(_))
        && matches!(reset.as_ref(), ModelItem::ContinuationReset)
        && matches!(answer.as_ref(), ModelItem::Text(_))
        && matches!(finish.as_ref(), ModelItem::ResponseEnd))
    );
}

#[test]
fn unreplayable_inbox_context_does_not_commit_the_receipt_or_dequeue_input() {
    let mut fixture = Fixture::new();
    let (execution, _, _) = live_boundary(&mut fixture);
    let inbox = inject(&mut fixture, execution);
    let before = fixture.selected_cut();
    let commit = fixture.owner.accept_inbox(
        &mut fixture.c,
        execution,
        &[inbox],
        Some(super::context::UpdateBatch {
            id: ItemId::new(),
            records: vec![fixture_skill("first"), fixture_skill("duplicate")],
            reset_continuation: false,
        }),
    );
    assert!(matches!(commit, Err(AshError::App(AppError::Forbidden))));
    assert!(fixture.selected_cut() == before);
    let marks: i64 = fixture
        .c
        .query_row(
            "SELECT count(*) FROM branch_marks WHERE kind='inputs_received'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(marks, 0);
    let queued: i64 = fixture
        .c
        .query_row(
            "SELECT count(*) FROM queue WHERE item_id=?1",
            [inbox.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(queued, 1);
    fixture
        .owner
        .accept_inbox(&mut fixture.c, execution, &[inbox], None)
        .unwrap();
}

#[test]
fn live_compaction_commits_frozen_baseline_without_closing_the_execution() {
    let mut fixture = Fixture::new();
    let (execution, covered, through) = live_boundary(&mut fixture);
    let pending = ItemId::new();
    fixture
        .owner
        .send_text(
            &mut fixture.c,
            fixture.scope,
            pending,
            InputMode::Inject,
            "reserved inbox",
        )
        .unwrap();
    let reserved = fixture
        .owner
        .reserve_inbox(&fixture.c, execution)
        .unwrap()
        .unwrap();
    assert_eq!(reserved.inputs[0].id, pending);
    let item = ItemId::new();
    let wrong = Cut {
        span: Uuid::new_v4(),
        ..covered
    };
    assert!(matches!(
        fixture
            .owner
            .start_live_compaction(&mut fixture.c, execution, item, wrong, through),
        Err(AshError::App(AppError::Conflict))
    ));
    fixture
        .owner
        .start_live_compaction(&mut fixture.c, execution, item, covered, through)
        .unwrap();
    let opening = fixture.owner.open(&fixture.c, fixture.scope).unwrap();
    let running = opening.snapshot().baseline.live_summary.as_ref().unwrap();
    assert_eq!((running.id, running.phase), (item, SummaryPhase::Running));
    let system = ash_core::render_system(&[]);
    assert_eq!(
        fixture
            .owner
            .finish_live_compaction(
                &mut fixture.c,
                execution,
                LiveCompletion::Finished {
                    text: "tool result was 3".into(),
                    values: vec![],
                    system: system.clone(),
                }
            )
            .unwrap(),
        SummaryPhase::Finished
    );
    assert!(
        matches!(fixture.summary(), Body::LiveFinished { text, covered: saved, through: last, values, system: frozen }
        if text == "tool result was 3" && saved == covered && last == through && values.is_empty() && frozen == system)
    );
    assert_eq!(
        branch(&fixture.c, fixture.scope).unwrap().execution,
        Some(execution)
    );
    fixture
        .owner
        .accept_inbox(&mut fixture.c, execution, &[pending], None)
        .unwrap();
    fixture.answer(execution, "final text after compaction");
    fixture.close(execution);
}

#[test]
fn live_compaction_is_cancelled_by_stop_before_closing_the_execution() {
    let mut fixture = Fixture::new();
    let (execution, cut, through) = live_boundary(&mut fixture);
    let item = ItemId::new();
    fixture
        .owner
        .start_live_compaction(&mut fixture.c, execution, item, cut, through)
        .unwrap();
    fixture.owner.stop_claims(execution).unwrap();
    fixture
        .owner
        .finish(&mut fixture.c, execution, ExecutionOutcome::Cancelled)
        .unwrap();
    assert!(matches!(fixture.summary(), Body::LiveCancelled));
    assert!(branch(&fixture.c, fixture.scope)
        .unwrap()
        .execution
        .is_none());
}

#[test]
fn live_compaction_recovery_discards_unconfirmed_summary_reservation() {
    let mut fixture = Fixture::new();
    let (execution, cut, through) = live_boundary(&mut fixture);
    let item = ItemId::new();
    fixture
        .owner
        .start_live_compaction(&mut fixture.c, execution, item, cut, through)
        .unwrap();
    drop(fixture.owner);
    let mut recovered = {
        let tx = fixture.c.transaction().unwrap();
        let owner = SessionOwner::boot_in(&tx, fixture.scope, false).unwrap();
        tx.commit().unwrap();
        owner
    };
    let opening = recovered.open(&fixture.c, fixture.scope).unwrap();
    assert!(opening.snapshot().baseline.live_summary.is_none());
    let present: bool = fixture
        .c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM items WHERE id=?1)",
            [item.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!present);
}

#[test]
fn summary_reads_session_facts_together_and_prefers_live_text() {
    use super::super::tests::count_selects;
    use crate::storage::{encode, get_session};
    let mut f = Fixture::new();
    let config = ash_agent::AgentConfig::new(ModelId::new("fixture/model"), None, None);
    f.c.execute("UPDATE sessions SET config=?1", [encode(&config).unwrap()])
        .unwrap();
    f.owner.text_summaries = true;
    let session = get_session(&f.c, f.scope.session_id).unwrap();
    let empty = count_selects(&mut f.c, |c| {
        let summary = crate::session::summary::current(c, Some(&f.owner), session, false).unwrap();
        assert_eq!(summary.status, SessionStatus::Idle);
        assert_eq!(summary.queued, 0);
        assert!(summary.current_step.is_none());
    });
    let (execution, input, _) = f.claim("question");
    f.accept(execution, input);
    let reply = f.answer(execution, "confirmed");
    f.close(execution);
    let (execution, input, _) = f.claim("again");
    f.accept(execution, input);
    let session = get_session(&f.c, f.scope.session_id).unwrap();
    let stored =
        crate::session::summary::current(&f.c, Some(&f.owner), session.clone(), false).unwrap();
    assert_eq!(stored.current_step.as_ref().unwrap().id, reply);
    let live = ItemId::new();
    f.owner
        .start_assistant_text(&mut f.c, execution, live, "draft")
        .unwrap();
    let running = count_selects(&mut f.c, |c| {
        let summary = crate::session::summary::current(c, Some(&f.owner), session, true).unwrap();
        assert_eq!(summary.status, SessionStatus::Stopping);
        assert_eq!(summary.current_step.as_ref().unwrap().id, live);
        assert!(summary.active_started_at.is_some());
    });
    assert_eq!((empty, running), (1, 1));
}
