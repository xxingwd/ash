use super::super::tests::fixture_with_hidden_input;
use super::*;
use ash_core::{AshError, SessionId};

const OCCURRENCE: i64 = 1_700_000_000_123;
const PROMPT: &str = "Check the fixture";

fn item(schedule: Uuid, scheduled_at: i64) -> ItemId {
    Uuid::new_v5(&schedule, &scheduled_at.to_be_bytes()).into()
}

fn fixture() -> (Connection, SessionOwner, BranchScope, BranchScope) {
    let (mut c, selected, hidden, _) = fixture_with_hidden_input();
    c.execute(
        "INSERT INTO bots(session_id,enabled) VALUES (?1,1)",
        [selected.session_id.to_string()],
    )
    .unwrap();
    let owner = SessionOwner::load(&mut c, selected).unwrap();
    (c, owner, selected, hidden)
}

fn stage(
    owner: &SessionOwner,
    tx: &Transaction<'_>,
    scope: BranchScope,
    schedule: Uuid,
    at: i64,
    mode: InputMode,
) -> ScheduledInputStage {
    owner
        .stage_scheduled_input(tx, scope, item(schedule, at), schedule, at, PROMPT, mode)
        .unwrap()
}

#[test]
fn scheduled_input_is_atomic_and_preserves_provenance_through_claim_and_reload() {
    let (mut c, mut owner, scope, _) = fixture();
    let schedule = Uuid::from_u128(1);
    let id = item(schedule, OCCURRENCE);
    let source = InputSource::ScheduledTask {
        schedule_id: schedule,
        scheduled_at: OCCURRENCE,
    };
    c.execute_batch("CREATE TEMP TABLE occurrence_fixture(id TEXT PRIMARY KEY)")
        .unwrap();
    {
        let tx = c.transaction().unwrap();
        let staged = stage(
            &owner,
            &tx,
            scope,
            schedule,
            OCCURRENCE,
            InputMode::Followup,
        );
        assert_eq!(staged.result, ScheduledInputResult::Queued(id));
        assert!(staged.wake && staged.publication.is_some());
        tx.execute(
            "INSERT INTO occurrence_fixture VALUES (?1)",
            [id.to_string()],
        )
        .unwrap();
        tx.rollback().unwrap();
    }
    assert_eq!(branch(&c, scope).unwrap().dispatch, DispatchState::Idle);
    assert_eq!(
        c.query_row("SELECT count(*) FROM occurrence_fixture", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(first_start_input(&c, scope).unwrap().is_none());

    let tx = c.transaction().unwrap();
    let staged = stage(
        &owner,
        &tx,
        scope,
        schedule,
        OCCURRENCE,
        InputMode::Followup,
    );
    tx.execute(
        "INSERT INTO occurrence_fixture VALUES (?1)",
        [id.to_string()],
    )
    .unwrap();
    tx.commit().unwrap();
    owner.publication.publish(staged.publication.unwrap());
    let entry = first_start_input(&c, scope).unwrap().unwrap();
    assert_eq!((entry.id, entry.source), (id, source));
    assert_eq!(
        queued_input(&c, scope, &entry).unwrap(),
        Input::user(PROMPT)
    );
    assert!(matches!(
        replay_user(&c, scope, id, &Input::user(PROMPT), InputMode::Followup),
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        owner.withdraw_input(&mut c, id, false),
        Err(AshError::App(AppError::Conflict))
    ));
    let (execution, claim, _, _) = owner.start_execution(&mut c, scope, id).unwrap();
    owner
        .accept_engine_input(&mut c, execution, claim.position)
        .unwrap();
    owner
        .finish(&mut c, execution, ExecutionOutcome::Done)
        .unwrap();
    let reopened = SessionOwner::load(&mut c, scope).unwrap();
    let confirmed = reopened
        .confirmed_user_text(&mut c, scope, claim.position)
        .unwrap()
        .unwrap();
    assert_eq!(confirmed.source, source.claimed(entry.submission));
    let selected = branch(&c, scope).unwrap();
    assert_eq!(
        model_history::project(&c, scope, selected.head, &Input::user("next"))
            .unwrap()
            .history()
            .len(),
        1
    );
}

#[test]
fn scheduled_input_coalesces_only_in_selected_pending_queue_and_inject_stays_passive() {
    let (mut c, mut owner, scope, hidden) = fixture();
    let schedule = Uuid::from_u128(2);
    let id = item(schedule, OCCURRENCE);
    let tx = c.transaction().unwrap();
    // The inherited fixture seeds queue order 1 directly, without the allocator.
    tx.execute(
        "UPDATE branches SET next_queue=2 WHERE id=?1",
        [hidden.branch_id.to_string()],
    )
    .unwrap();
    insert_submission(
        &tx,
        hidden,
        ItemId::from(Uuid::from_u128(99)),
        InputMode::Followup,
        InputSource::ScheduledTask {
            schedule_id: schedule,
            scheduled_at: OCCURRENCE - 1,
        },
        &Input::user(PROMPT),
        "2026-01-01T00:00:00Z",
    )
    .unwrap();
    let staged = stage(&owner, &tx, scope, schedule, OCCURRENCE, InputMode::Inject);
    assert_eq!(staged.result, ScheduledInputResult::Queued(id));
    assert!(!staged.wake);
    tx.commit().unwrap();
    owner.publication.publish(staged.publication.unwrap());
    assert_eq!(branch(&c, scope).unwrap().dispatch, DispatchState::Idle);
    assert!(first_start_input(&c, scope).unwrap().is_none());

    let tx = c.transaction().unwrap();
    for (time, mode, expected) in [
        (
            OCCURRENCE,
            InputMode::Inject,
            ScheduledInputResult::Replay(id),
        ),
        (
            OCCURRENCE + 1,
            InputMode::Followup,
            ScheduledInputResult::Coalesced,
        ),
    ] {
        let staged = stage(&owner, &tx, scope, schedule, time, mode);
        assert_eq!(staged.result, expected);
        assert!(!staged.wake && staged.publication.is_none());
    }
    assert!(matches!(
        owner.stage_scheduled_input(
            &tx,
            scope,
            id,
            schedule,
            OCCURRENCE,
            "different",
            InputMode::Inject
        ),
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        owner.stage_scheduled_input(
            &tx,
            BranchScope {
                session_id: SessionId::from(Uuid::from_u128(100)),
                ..scope
            },
            id,
            schedule,
            OCCURRENCE,
            PROMPT,
            InputMode::Inject
        ),
        Err(AshError::App(AppError::NotFound))
    ));
}

#[test]
fn paused_schedules_can_replay_but_cannot_add_or_coalesce_new_input() {
    let (mut c, mut owner, scope, _) = fixture();
    let schedule = Uuid::new_v4();
    let tx = c.transaction().unwrap();
    let staged = stage(&owner, &tx, scope, schedule, OCCURRENCE, InputMode::Inject);
    tx.commit().unwrap();
    owner.publication.publish(staged.publication.unwrap());
    crate::storage::dispatch::set(&c, scope.session_id, DispatchState::Paused).unwrap();
    let tx = c.transaction().unwrap();
    let replay = stage(&owner, &tx, scope, schedule, OCCURRENCE, InputMode::Inject);
    assert_eq!(
        replay.result,
        ScheduledInputResult::Replay(item(schedule, OCCURRENCE))
    );
    assert!(!replay.wake);
    for mode in [InputMode::Followup, InputMode::Inject] {
        assert!(matches!(
            owner.stage_scheduled_input(
                &tx,
                scope,
                item(schedule, OCCURRENCE + 1),
                schedule,
                OCCURRENCE + 1,
                PROMPT,
                mode,
            ),
            Err(AshError::App(AppError::Busy))
        ));
    }
}
