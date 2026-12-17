use super::*;
use ash_core::SessionId;

fn scope(session: u128, branch: u128) -> BranchScope {
    BranchScope {
        session_id: SessionId::from(Uuid::from_u128(session)),
        branch_id: BranchId::from(Uuid::from_u128(branch)),
    }
}

#[test]
fn idle_agent_delivery_counts_the_sender_before_granting_dispatch() {
    let (mut c, parent, child) = fixture();
    let mut owner = SessionOwner::load(&mut c, parent).unwrap();
    let item = ItemId::new();
    let question = "q".repeat(MAX_TEXT_BYTES);
    let answer = "a".repeat(MAX_TEXT_BYTES - 4);
    owner
        .send_text(&mut c, parent, item, InputMode::Followup, &question)
        .unwrap();
    let (execution, claim, _, _) = owner.start_execution(&mut c, parent, item).unwrap();
    owner
        .accept_engine_input(&mut c, execution, claim.position)
        .unwrap();
    let reply = ItemId::new();
    owner
        .start_assistant_text(&mut c, execution, reply, &answer)
        .unwrap();
    owner
        .settle_assistant_text(&mut c, execution, reply, answer.len())
        .unwrap();
    owner
        .finish(&mut c, execution, ExecutionOutcome::Done)
        .unwrap();

    owner.validate_text_prefix(&c, parent, "ok").unwrap();
    let tx = c.transaction().unwrap();
    assert!(matches!(
        owner.stage_agent_message(
            &tx,
            parent,
            ItemId::new(),
            &Input::user("ok"),
            crate::ChildSource {
                scope: child,
                item: ItemId::new()
            },
            InputMode::Steer
        ),
        Err(AshError::App(AppError::PayloadTooLarge))
    ));
    assert_eq!(
        queue(&tx, parent, &branch(&tx, parent).unwrap())
            .unwrap()
            .total,
        0
    );
}

#[test]
fn long_agent_message_keeps_full_input_when_it_enters_the_queue_window() {
    let (mut c, parent, child) = fixture();
    let mut owner = SessionOwner::load(&mut c, parent).unwrap();
    let first = ItemId::new();
    for i in 0..QUEUE_WINDOW {
        let item = if i == 0 { first } else { ItemId::new() };
        owner
            .send_text(&mut c, parent, item, InputMode::Followup, "queued")
            .unwrap();
    }
    let text = "界".repeat(MAX_TEXT_BYTES / 3 + 1);
    let id = ItemId::new();
    let tx = c.transaction().unwrap();
    let (plan, _) = owner
        .stage_agent_message(
            &tx,
            parent,
            id,
            &Input::user(&text),
            crate::ChildSource {
                scope: child,
                item: ItemId::new(),
            },
            InputMode::Steer,
        )
        .unwrap();
    tx.commit().unwrap();
    owner.publication.publish(plan);

    owner.start_execution(&mut c, parent, first).unwrap();
    let pending = queue(&c, parent, &branch(&c, parent).unwrap()).unwrap();
    let last = pending.entries.last().unwrap();
    assert_eq!(last.id, id);
    assert!(matches!(
        last.content.as_slice(),
        [MessageContentView::Text {
            truncated: true,
            ..
        }]
    ));
    assert_eq!(
        queued_input(&c, parent, last).unwrap().text(),
        format!("[agent session_id={}]\n{text}", child.session_id)
    );
}

#[test]
fn identical_failures_keep_their_child_and_execution_when_queued_together() {
    let (mut c, parent, _) = fixture();
    let mut owner = SessionOwner::load(&mut c, parent).unwrap();
    let reports = [3, 6].map(|id| AgentFinished {
        session_id: SessionId::from(Uuid::from_u128(id)),
        execution_id: ExecutionId(Uuid::new_v4()),
        result: ExecutionOutcome::Failed(ErrorInfo::Timeout),
    });
    for report in reports {
        let tx = c.transaction().unwrap();
        let (plan, wake) = owner.stage_report(&tx, report, None, false).unwrap();
        assert!(wake);
        tx.commit().unwrap();
        owner.publication.publish(plan);
    }
    let pending = queue(&c, parent, &branch(&c, parent).unwrap()).unwrap();
    assert_eq!(pending.entries.len(), 2);
    for (entry, report) in pending.entries.iter().zip(reports) {
        let input = queued_input(&c, parent, entry).unwrap();
        assert_eq!(
            input.text(),
            format!(
                "[agent_finished session_id={} execution_id={}]\nThe model request timed out.",
                report.session_id, report.execution_id.0
            )
        );
    }
}

#[test]
fn report_excerpt_only_marks_truncation_beyond_the_character_limit() {
    let full = "界".repeat(2048);
    assert_eq!(report_excerpt(&full), full);
    assert_eq!(
        report_excerpt(&format!("{full}末")),
        format!("{full}\n[Output truncated]")
    );
}

fn session(tx: &Transaction<'_>, target: BranchScope, project: &str, parent: Option<SessionId>) {
    tx.execute("INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,config,created_at,updated_at,usage)
        VALUES (?1,?2,?3,?4,?5,'fixture','{}',?6,?6,?7)", params![target.session_id.to_string(), project, parent.map(|id| id.to_string()), parent.unwrap_or(target.session_id).to_string(), target.branch_id.to_string(), "2026-01-01T00:00:00Z", serde_json::to_string(&Usage::default()).unwrap()]).unwrap();
    tx.execute(
        "INSERT INTO branches(id,session_id) VALUES (?1,?2)",
        params![target.branch_id.to_string(), target.session_id.to_string()],
    )
    .unwrap();
}

fn fixture() -> (Connection, BranchScope, BranchScope) {
    let mut c = Connection::open_in_memory().unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    ash_migrate::initialize_flat_preview(&c).unwrap();
    let parent = scope(1, 2);
    let child = scope(3, 4);
    let project = Uuid::from_u128(5).to_string();
    let tx = c.transaction().unwrap();
    tx.execute(
        "INSERT INTO projects(id,directory) VALUES (?1,'/fixture-only')",
        [&project],
    )
    .unwrap();
    session(&tx, parent, &project, None);
    session(&tx, child, &project, Some(parent.session_id));
    tx.commit().unwrap();
    (c, parent, child)
}

#[test]
fn agent_input_proof_requires_an_accepted_input_from_the_current_execution() {
    let (mut c, parent, _) = fixture();
    let mut owner = SessionOwner::load(&mut c, parent).unwrap();
    let older = ItemId::from(Uuid::from_u128(11));
    let current = ItemId::from(Uuid::from_u128(12));
    let prompt = Input::user("test instructions");
    owner
        .send(&mut c, parent, older, &prompt, InputMode::Followup)
        .unwrap();
    assert!(require_consumed_source(&c, parent, older).is_err());
    let (execution, claim, _, _) = owner.start_execution(&mut c, parent, older).unwrap();
    assert!(require_consumed_source(&c, parent, older).is_err());
    owner
        .accept_engine_input(&mut c, execution, claim.position)
        .unwrap();
    require_consumed_source(&c, parent, older).unwrap();
    owner
        .finish(&mut c, execution, ExecutionOutcome::Done)
        .unwrap();
    assert!(require_consumed_source(&c, parent, older).is_err());
    owner
        .send(&mut c, parent, current, &prompt, InputMode::Followup)
        .unwrap();
    let (execution, claim, _, _) = owner.start_execution(&mut c, parent, current).unwrap();
    owner
        .accept_engine_input(&mut c, execution, claim.position)
        .unwrap();
    assert!(require_consumed_source(&c, parent, older).is_err());
    require_consumed_source(&c, parent, current).unwrap();
}

#[test]
fn agent_input_stages_the_child_queue_and_keeps_exact_provenance_after_claim() {
    let (mut c, parent, child) = fixture();
    let parent_item = ItemId::from(Uuid::from_u128(11));
    let item = ItemId::from(Uuid::from_u128(12));
    let input = Input::user("fixture child instructions");
    let tx = c.transaction().unwrap();
    enqueue_agent(&tx, child, item, &input, parent, parent_item).unwrap();
    assert!(replay_agent(
        &tx,
        child,
        item,
        &input,
        parent,
        parent_item,
        InputMode::Followup
    )
    .unwrap());
    tx.rollback().unwrap();
    assert!(!replay_agent(
        &c,
        child,
        item,
        &input,
        parent,
        parent_item,
        InputMode::Followup
    )
    .unwrap());
    assert!(first_start_input(&c, child).unwrap().is_none());

    let tx = c.transaction().unwrap();
    enqueue_agent(&tx, child, item, &input, parent, parent_item).unwrap();
    tx.commit().unwrap();
    let entry = first_start_input(&c, child).unwrap().unwrap();
    assert_eq!(entry.source, source(parent, parent_item));
    assert!(replay_user(&c, child, item, &input, InputMode::Followup).is_err());
    assert!(replay_agent(&c, child, item, &input, parent, item, InputMode::Followup).is_err());
    let mut owner = SessionOwner::load(&mut c, child).unwrap();
    let (execution, claim, _, _) = owner.start_execution(&mut c, child, item).unwrap();
    owner
        .accept_engine_input(&mut c, execution, claim.position)
        .unwrap();
    owner
        .finish(&mut c, execution, ExecutionOutcome::Done)
        .unwrap();
    assert!(replay_agent(
        &c,
        child,
        item,
        &input,
        parent,
        parent_item,
        InputMode::Followup
    )
    .unwrap());
    let history = owner
        .confirmed_user_text(&mut c, child, claim.position)
        .unwrap()
        .unwrap();
    assert_eq!(history.source, entry.source.claimed(entry.submission));
    let head = branch(&c, child).unwrap().head;
    let context = model_history::project(&c, child, head, &Input::user("next")).unwrap();
    let [(replayed, _)] = context.history() else {
        panic!("missing child instructions")
    };
    assert_eq!(
        replayed.text(),
        format!(
            "[agent session_id={}]\nfixture child instructions",
            parent.session_id
        )
    );
    assert!(!c
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .exists([])
        .unwrap());
}

#[test]
fn agent_recovery_reports_interrupted_execution_once_without_granting_dispatch() {
    let (mut c, parent, child) = fixture();
    let item = ItemId::from(Uuid::from_u128(12));
    let mut owner = SessionOwner::load(&mut c, child).unwrap();
    owner
        .send(
            &mut c,
            child,
            item,
            &Input::user("interrupted task"),
            InputMode::Followup,
        )
        .unwrap();
    let (execution, claim, _, _) = owner.start_execution(&mut c, child, item).unwrap();
    owner
        .accept_engine_input(&mut c, execution, claim.position)
        .unwrap();
    c.execute(
        "UPDATE sessions SET dispatch_state='paused' WHERE id=?1",
        [parent.session_id.to_string()],
    )
    .unwrap();
    for _ in 0..2 {
        let tx = c.transaction().unwrap();
        SessionOwner::recover_in(&tx, child, Some(parent)).unwrap();
        tx.commit().unwrap();
    }
    let selected = branch(&c, parent).unwrap();
    assert_eq!(selected.dispatch, DispatchState::Paused);
    assert!(selected.execution.is_none());
    let queue = queue(&c, parent, &selected).unwrap();
    assert_eq!(queue.total, 1);
    assert_eq!(queue.entries[0].mode, InputMode::Inject);
    assert_eq!(
        queue.entries[0].source,
        InputSource::AgentFinished {
            report: AgentFinished {
                session_id: child.session_id,
                execution_id: execution,
                result: ExecutionOutcome::Interrupted
            },
        }
    );
}

#[test]
fn abnormal_reports_obey_parent_pause_and_stop() {
    for (dispatch, stopping, outcome, expected) in [
        (
            DispatchState::Idle,
            false,
            ExecutionOutcome::MaxTokens,
            InputMode::Steer,
        ),
        (
            DispatchState::Paused,
            false,
            ExecutionOutcome::Failed(ErrorInfo::Timeout),
            InputMode::Inject,
        ),
        (
            DispatchState::Idle,
            true,
            ExecutionOutcome::Failed(ErrorInfo::Timeout),
            InputMode::Inject,
        ),
        (
            DispatchState::Idle,
            false,
            ExecutionOutcome::Cancelled,
            InputMode::Inject,
        ),
    ] {
        let (mut c, parent, child) = fixture();
        crate::storage::dispatch::set(&c, parent.session_id, dispatch).unwrap();
        let owner = SessionOwner::load(&mut c, parent).unwrap();
        let report = AgentFinished {
            session_id: child.session_id,
            execution_id: ExecutionId(Uuid::new_v4()),
            result: outcome,
        };
        let tx = c.transaction().unwrap();
        let (_, wake) = owner.stage_report(&tx, report, None, stopping).unwrap();
        let selected = branch(&tx, parent).unwrap();
        let queue = queue(&tx, parent, &selected).unwrap();
        assert_eq!(queue.entries[0].mode, expected);
        assert_eq!(wake, expected == InputMode::Steer);
        assert_eq!(
            selected.dispatch,
            if wake {
                DispatchState::Queued
            } else {
                dispatch
            }
        );
    }
}

#[test]
fn paused_receiver_rejects_agent_messages_until_explicit_user_input() {
    let (mut c, parent, child) = fixture();
    crate::storage::dispatch::set(&c, parent.session_id, DispatchState::Paused).unwrap();
    let mut owner = SessionOwner::load(&mut c, parent).unwrap();
    let tx = c.transaction().unwrap();
    assert!(matches!(
        owner.stage_agent_message(
            &tx,
            parent,
            ItemId::new(),
            &Input::user("ping"),
            crate::ChildSource {
                scope: child,
                item: ItemId::new()
            },
            InputMode::Steer
        ),
        Err(AshError::App(AppError::Busy))
    ));
    tx.rollback().unwrap();
    let input = Input::user("continue");
    assert!(!owner
        .send(&mut c, parent, ItemId::new(), &input, InputMode::Inject)
        .unwrap());
    assert_eq!(branch(&c, parent).unwrap().dispatch, DispatchState::Paused);
    assert!(owner
        .send(&mut c, parent, ItemId::new(), &input, InputMode::Followup)
        .unwrap());
    assert_eq!(branch(&c, parent).unwrap().dispatch, DispatchState::Queued);
}
