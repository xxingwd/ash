use super::*;
use crate::{
    session::tests::fixture_with_abandoned_execution,
    session_publication::{ErrorInfo, ExecutionResult},
};
use ash_core::{AshError, BranchId};
use rusqlite::params;

#[tokio::test]
async fn failed_boot_commit_never_admits_and_restart_expires_only_stale_grants() {
    let (c, active) = fixture_with_abandoned_execution();
    c.execute("UPDATE sessions SET dispatch_state='queued'", [])
        .unwrap();
    let others = ["queued", "resume", "paused"].map(|state| {
        let scope = BranchScope {
            session_id: SessionId::new(),
            branch_id: BranchId::new(),
        };
        let session = scope.session_id.to_string();
        let branch = scope.branch_id.to_string();
        c.execute(
            "INSERT INTO sessions(id, selected_branch_id, dispatch_state) VALUES (?1,?2,?3)",
            params![session, branch, state],
        )
        .unwrap();
        c.execute(
            "INSERT INTO branches(id,session_id,head_span_id,head_position,history_head,next_position,queue_version,next_queue) VALUES (?1,?2,NULL,NULL,NULL,1,0,1)",
            params![branch, session],
        )
        .unwrap();
        scope
    });
    c.commit_hook(Some(|| true)).unwrap();
    let (store, worker) = Store::in_memory_fixture(c);
    assert!(matches!(
        store.initialize_sessions().await,
        Err(AshError::App(AppError::OutcomeUnknown))
    ));
    for scope in [active, others[0], others[1], others[2]] {
        assert!(matches!(
            store.open_session(scope).await,
            Err(AshError::App(AppError::StorageUnavailable))
        ));
    }
    let denied: Result<()> = store
        .with_session(active, |_, _| panic!("failed startup cannot admit"))
        .await;
    assert!(matches!(
        denied,
        Err(AshError::App(AppError::StorageUnavailable))
    ));
    store
        .call(move |c| {
            c.commit_hook(None::<fn() -> bool>).map_err(db)?;
            let active_state = c
                .query_row(
                    "SELECT dispatch_state FROM sessions WHERE id=?1 AND execution_id IS NOT NULL",
                    [active.session_id.to_string()],
                    |r| r.get::<_, String>(0),
                )
                .map_err(db)?;
            assert_eq!(active_state, "queued");
            assert_eq!(
                c.query_row("SELECT count(*) FROM branch_marks", [], |r| r
                    .get::<_, i64>(0))
                    .map_err(db)?,
                0
            );
            Ok(())
        })
        .await
        .unwrap();
    store.close().await.unwrap();
    let (store, worker) = Store::in_memory_fixture(worker.join().unwrap());
    store.initialize_sessions().await.unwrap();
    let opening = store.open_session(active).await.unwrap();
    assert_eq!(
        opening.snapshot().baseline.last_result,
        Some(ExecutionResult::Failed(ErrorInfo::Interrupted))
    );
    assert!(opening.snapshot().baseline.execution_id.is_none());
    store.initialize_sessions().await.unwrap();
    assert_eq!(
        store
            .open_session(active)
            .await
            .unwrap()
            .snapshot()
            .baseline
            .history_head,
        opening.snapshot().baseline.history_head
    );
    store
        .call(move |c| {
            for (scope, want) in [active, others[0], others[1], others[2]]
                .into_iter()
                .zip(["idle", "idle", "idle", "paused"])
            {
                let state = c
                    .query_row(
                        "SELECT dispatch_state FROM sessions WHERE id=?1",
                        [scope.session_id.to_string()],
                        |r| r.get::<_, String>(0),
                    )
                    .map_err(db)?;
                assert_eq!(state, want);
            }
            assert_eq!(
                c.query_row("SELECT count(*) FROM branch_marks", [], |r| r
                    .get::<_, i64>(0))
                    .map_err(db)?,
                1
            );
            Ok(())
        })
        .await
        .unwrap();
    store.close().await.unwrap();
    worker.join().unwrap();
}

#[tokio::test]
async fn catalog_starts_with_projects_in_stored_order() {
    let c = Connection::open_in_memory().unwrap();
    c.pragma_update(None, "foreign_keys", true).unwrap();
    ash_migrate::initialize_flat_preview(&c).unwrap();
    let first = ash_core::ProjectId::new();
    let second = ash_core::ProjectId::new();
    c.execute(
        "INSERT INTO projects(id,directory,sort_order) VALUES (?1,'/second',2), (?2,'/first',1)",
        params![second.to_string(), first.to_string()],
    )
    .unwrap();
    let (store, worker) = Store::in_memory_fixture(c);
    store.initialize_host("fixture/model".into()).await.unwrap();
    let catalog = store.open_catalog().await.unwrap();
    assert_eq!(
        catalog
            .snapshot()
            .projects
            .iter()
            .map(|project| project.id)
            .collect::<Vec<_>>(),
        [first, second]
    );
    assert!(catalog.snapshot().sessions.is_empty());
    store.close().await.unwrap();
    worker.join().unwrap();
}
