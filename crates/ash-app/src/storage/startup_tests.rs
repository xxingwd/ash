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

async fn catalog_fixture(count: usize) -> (tempfile::TempDir, Store, SessionId) {
    use crate::storage::{configured_root, session_access};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_item(dir.path().to_owned()).await.unwrap();
    let root = SessionId::new();
    store
        .call(move |c| {
            let project = ash_core::ProjectId::new();
            let tx = c.transaction().map_err(db)?;
            tx.execute(
                "INSERT INTO projects(id,directory) VALUES (?1,'/fixture')",
                [project.to_string()],
            )
            .map_err(db)?;
            let config =
                ash_agent::AgentConfig::new(ash_core::ModelId::new("fixture/model"), None, None);
            for i in 0..count {
                let id = if i == 0 { root } else { SessionId::new() };
                session_access::insert_root(&tx, &configured_root(id, project, config.clone()))?;
            }
            tx.commit().map_err(db)
        })
        .await
        .unwrap();
    store.close().await.unwrap();
    let store = Store::open_item(dir.path().to_owned()).await.unwrap();
    (dir, store, root)
}

#[tokio::test]
#[ignore = "isolated SQLite cold-start and catalog benchmark"]
async fn catalog_scale() {
    use std::time::Instant;
    fn rss() -> String {
        std::fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .filter(|l| l.starts_with("VmRSS:") || l.starts_with("VmHWM:"))
            .collect::<Vec<_>>()
            .join(" ")
    }
    let (_dir, store, root) = catalog_fixture(10_000).await;
    eprintln!("before boot {}", rss());
    let start = Instant::now();
    store.initialize_host("fixture/model".into()).await.unwrap();
    eprintln!("boot {:?} {}", start.elapsed(), rss());
    let start = Instant::now();
    let first = store.open_catalog().await;
    eprintln!(
        "first {:?} rows {:?} {}",
        start.elapsed(),
        first.as_ref().map(|w| w.snapshot().sessions.len()),
        rss()
    );
    let start = Instant::now();
    let (second, third, write) = tokio::join!(
        store.open_catalog(),
        store.open_catalog(),
        store.rename_session(root, "changed".into(), 0, None)
    );
    write.unwrap();
    eprintln!(
        "two reconnects + write {:?} {} {}",
        start.elapsed(),
        second.is_ok() && third.is_ok(),
        rss()
    );
    drop((first, second, third));
    let start = Instant::now();
    store
        .rename_session(root, "updated".into(), 1, None)
        .await
        .unwrap();
    eprintln!("rename {:?} {}", start.elapsed(), rss());
    store.close().await.unwrap();
}

#[tokio::test]
async fn catalog_rename_reads_only_the_target_and_notifies_both_windows() {
    use crate::session_publication::{CatalogEvent, Delivery};
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    use std::cell::Cell;
    thread_local! { static READS: Cell<usize> = const { Cell::new(0) }; }
    for count in [1, 16, 32, 64] {
        let (_dir, store, root) = catalog_fixture(count).await;
        store.initialize_host("fixture/model".into()).await.unwrap();
        let mut windows = Vec::new();
        for revision in 0..2 {
            if revision == 1 {
                for _ in 0..2 {
                    let view = store.open_catalog().await.unwrap();
                    assert_eq!(view.snapshot().sessions.len(), count);
                    windows.push(view.start_after_snapshot());
                }
            }
            store
                .call(|c| {
                    READS.set(0);
                    c.trace_v2(
                        TraceEventCodes::SQLITE_TRACE_STMT,
                        Some(|event| {
                            if let TraceEvent::Stmt(_, sql) = event {
                                if sql.trim_start().starts_with("SELECT") {
                                    READS.set(READS.get() + 1);
                                }
                            }
                        }),
                    );
                    Ok(())
                })
                .await
                .unwrap();
            store
                .rename_session(root, format!("title {revision}"), revision, None)
                .await
                .unwrap();
            let reads = store
                .call(|c| {
                    c.trace_v2(TraceEventCodes::empty(), None);
                    Ok(READS.get())
                })
                .await
                .unwrap();
            eprintln!(
                "sessions={count} observers={} rename={reads}",
                windows.len()
            );
            assert!(reads <= 12, "{count} sessions required {reads} queries");
            for window in &mut windows {
                let Some(Delivery::Batch(batch)) =
                    tokio::time::timeout(std::time::Duration::from_secs(1), window.recv())
                        .await
                        .unwrap()
                else {
                    panic!("missing rename")
                };
                assert!(
                    matches!(&batch.events[..], [CatalogEvent::SessionsUpdated{sessions,removed}] if removed.is_empty() && sessions.len()==1 && sessions[0].session.id==root && sessions[0].session.revision==revision+1)
                );
            }
        }
        store.close().await.unwrap();
    }
}

#[tokio::test]
async fn catalog_snapshot_is_independent_of_mailbox_batch_size() {
    for count in [63, 64, 65] {
        let (_dir, store, _) = catalog_fixture(count).await;
        store.initialize_host("fixture/model".into()).await.unwrap();
        let view = store.open_catalog().await.unwrap();
        assert_eq!(view.snapshot().projects.len(), 1);
        assert_eq!(view.snapshot().sessions.len(), count);
        store.close().await.unwrap();
    }
}

#[tokio::test]
async fn catalog_reads_two_lists_and_delivers_a_concurrent_commit_once() {
    use crate::session_publication::{CatalogEvent, Delivery};
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    thread_local! {static READS:std::cell::Cell<usize>=const{std::cell::Cell::new(0)};}
    let (_dir, store, id) = catalog_fixture(65).await;
    store.initialize_host("fixture/model".into()).await.unwrap();
    store
        .call(|c| {
            c.trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(|e| {
                    if let TraceEvent::Stmt(_, sql) = e {
                        if sql.trim_start().starts_with("SELECT") {
                            READS.set(READS.get() + 1);
                        }
                    }
                }),
            );
            Ok(())
        })
        .await
        .unwrap();
    let first = store.open_catalog().await.unwrap();
    let reads = store
        .call(|c| {
            c.trace_v2(TraceEventCodes::empty(), None);
            Ok(READS.get())
        })
        .await
        .unwrap();
    assert_eq!(reads, 2);
    let (second, write) = tokio::join!(
        store.open_catalog(),
        store.rename_session(id, "edited".into(), 0, None)
    );
    write.unwrap();
    for opening in [first, second.unwrap(), store.open_catalog().await.unwrap()] {
        let revision = opening
            .snapshot()
            .sessions
            .iter()
            .find(|r| r.session.id == id)
            .unwrap()
            .session
            .revision;
        let mut watch = opening.start_after_snapshot();
        if revision == 0 {
            let Some(Delivery::Batch(batch)) =
                tokio::time::timeout(std::time::Duration::from_secs(1), watch.recv())
                    .await
                    .unwrap()
            else {
                panic!("missing edit")
            };
            assert!(
                matches!(&batch.events[..],[CatalogEvent::SessionsUpdated{sessions,..}] if sessions.len()==1 && sessions[0].session.revision==1)
            );
        } else {
            assert_eq!(revision, 1);
        }
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), watch.recv())
                .await
                .is_err()
        );
    }
    store.close().await.unwrap();
}

#[tokio::test]
async fn only_observed_idle_sessions_stay_loaded_until_the_last_watch_drops() {
    async fn loaded(store: &Store) -> usize {
        store
            .writer_call(|_, owners| Ok(owners.sessions()?.active.len()))
            .await
            .unwrap()
    }
    let (_dir, store, id) = catalog_fixture(128).await;
    store.initialize_host("fixture/model".into()).await.unwrap();
    let catalog = store.open_catalog().await.unwrap();
    let row = catalog
        .snapshot()
        .sessions
        .iter()
        .find(|r| r.session.id == id)
        .unwrap();
    let scope = crate::storage::session_access::scope(&row.session);
    assert_eq!(loaded(&store).await, 0);
    let a = store
        .watch_session(scope, "fixture/model".into())
        .await
        .unwrap();
    let b = store
        .watch_session(scope, "fixture/model".into())
        .await
        .unwrap();
    drop(a);
    assert_eq!(loaded(&store).await, 1);
    drop(b);
    assert_eq!(loaded(&store).await, 0);
    store.close().await.unwrap();
}
