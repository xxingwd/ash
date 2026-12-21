use super::*;
use crate::{
    session::tests::fixture_with_abandoned_execution,
    session_publication::{ErrorInfo, ExecutionResult},
};
use ash_core::{AshError, BranchId};
use rusqlite::params;
use std::time::Duration;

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

#[tokio::test]
async fn item_and_preview_commit_writes_without_changing_open_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    let item = Store::open_item(dir.path().join("item")).await.unwrap();
    check_concurrent_commit(item).await;
    let preview = Store::open_flat_preview(dir.path().join("preview"), false)
        .await
        .unwrap();
    check_concurrent_commit(preview).await;
}

async fn check_concurrent_commit(store: Store) {
    fn count(c: &Connection) -> Result<i64> {
        c.query_row("SELECT count(*) FROM projects", [], |row| row.get(0))
            .map_err(db)
    }

    store
        .call(|c| {
            let mode: String = c
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .map_err(db)?;
            let sync: i64 = c
                .query_row("PRAGMA synchronous", [], |r| r.get(0))
                .map_err(db)?;
            assert_eq!(mode, "wal");
            assert_eq!(sync, 2); // FULL
            Ok(())
        })
        .await
        .unwrap();

    let (ready, wait) = tokio::sync::oneshot::channel();
    let (release, hold) = std::sync::mpsc::channel();
    let reader = store.clone();
    let task = tokio::spawn(async move {
        reader
            .read(move |c| {
                assert!(c.is_readonly(rusqlite::MAIN_DB).map_err(db)?);
                assert_eq!(count(c)?, 0);
                ready.send(()).unwrap();
                hold.recv_timeout(Duration::from_secs(5)).unwrap();
                count(c)
            })
            .await
    });
    wait.await.unwrap();
    let commit = tokio::time::timeout(
        Duration::from_secs(3),
        store.call(|c| {
            c.execute(
                "INSERT INTO projects(id,directory) VALUES (?1,'/wal-test')",
                [ash_core::ProjectId::new().to_string()],
            )
            .map_err(db)
        }),
    )
    .await;
    assert_eq!(commit.expect("writer blocked by reader").unwrap(), 1);
    assert_eq!(store.read(count).await.unwrap(), 1);

    let close = store.close();
    tokio::pin!(close);
    tokio::select! {
        result = &mut close => panic!("closed before the reader finished: {result:?}"),
        () = store.sender.closed() => {}
    }
    release.send(()).unwrap();
    assert_eq!(task.await.unwrap().unwrap(), 0);
    close.await.unwrap();
    assert!(matches!(
        store.read(count).await,
        Err(AshError::App(AppError::StorageUnavailable))
    ));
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
    let (_dir, store, root) = catalog_fixture(10_000).await;
    measure_catalog(store, root, 0).await;
}

#[tokio::test]
#[ignore = "isolated SQLite benchmark with 8k roots, 2k children and 100k messages"]
async fn catalog_scale_with_history() {
    let (dir, store, root) = catalog_fixture(10_000).await;
    store.call(seed_catalog_history).await.unwrap();
    store.close().await.unwrap();
    let store = Store::open_item(dir.path().to_owned()).await.unwrap();
    measure_catalog(store, root, 2_000).await;
}

fn seed_catalog_history(c: &mut Connection) -> Result<()> {
    let tx = c.transaction().map_err(db)?;
    let sessions = crate::storage::query(
        &tx,
        "SELECT id,selected_branch_id FROM sessions ORDER BY rowid",
        [],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )?;
    for (i, (id, branch)) in sessions.iter().enumerate() {
        let span = uuid::Uuid::new_v4().to_string();
        tx.prepare_cached("INSERT INTO history_spans VALUES(?1,?2,?3,1,10,NULL,NULL)")
            .map_err(db)?
            .execute([&span, id, branch])
            .map_err(db)?;
        let input = ItemId::new();
        for position in 1..=10 {
            let item = if position == 1 { input } else { ItemId::new() };
            let mut preview = if position % 2 == 0 {
                serde_json::json!({"source":"assistant","text":format!("answer {position}"),"truncated":false,"incomplete":false})
            } else {
                serde_json::json!({"source":"user","content":[{"kind":"text","text":"question","truncated":false}],
                        "submission":{"original_branch_id":branch,"original_mode":"inject","queue_order":(position+1)/2,"created_at":"2026-01-01T00:00:00Z"}})
            };
            let encoded_preview = preview.to_string();
            if position % 2 == 0 {
                preview.as_object_mut().unwrap().remove("truncated");
            } else {
                preview["content"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("truncated");
            }
            tx.prepare_cached(
                "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview)
                    VALUES(?1,?2,?3,?4,'message','public',?5,?6)",
            )
            .map_err(db)?
            .execute(params![
                item.to_string(),
                id,
                branch,
                position,
                preview.to_string(),
                encoded_preview
            ])
            .map_err(db)?;
        }
        tx.prepare_cached("UPDATE branches SET head_span_id=?2,head_position=10,history_head=10,next_position=11,next_queue=6 WHERE id=?1")
                .map_err(db)?.execute([branch,&span]).map_err(db)?;
        if i % 5 == 4 {
            let parent = &sessions[i - 1].0;
            tx.prepare_cached("UPDATE sessions SET root_id=?1,parent_id=?1 WHERE id=?2")
                .map_err(db)?
                .execute([parent, id])
                .map_err(db)?;
            tx.prepare_cached("INSERT INTO imported_agent_creations(child_id,parent_id,input_item_id,child_branch_id,source,request)
                    VALUES(?1,?2,?3,?4,'{}','{}')").map_err(db)?
                    .execute(params![id,parent,input.to_string(),branch]).map_err(db)?;
        }
    }
    tx.commit().map_err(db)
}

#[tokio::test]
async fn catalog_matches_individual_summaries_for_roots_and_children() {
    let (_dir, store, root) = catalog_fixture(5).await;
    store.call(move |c| {
        seed_catalog_history(c)?;
        c.execute(
            "UPDATE sessions SET name='named',title='title',last_result='done',revision=3 WHERE id=?1",
            [root.to_string()],
        ).map_err(db)?;
        Ok(())
    }).await.unwrap();
    store.initialize_host("fixture/model".into()).await.unwrap();
    let catalog = store.open_catalog().await.unwrap();
    let rows = catalog.snapshot().sessions.clone();
    assert_eq!(rows.len(), 5);
    assert!(rows.is_sorted_by_key(|row| row.session.id));
    let named = rows.iter().find(|r| r.session.id == root).unwrap();
    assert_eq!(named.session.name, "named");
    assert_eq!(named.session.title.as_deref(), Some("title"));
    assert_eq!(named.session.revision, 3);
    assert_eq!(named.last_result, Some(ExecutionResult::Done));
    assert_eq!(
        rows.iter()
            .filter(|r| r.session.parent_id.is_some())
            .count(),
        1
    );
    store
        .read(move |c| {
            for row in rows.iter() {
                let session = crate::storage::get_session(c, row.session.id)?;
                assert_eq!(
                    row,
                    &crate::session::summary::current(c, None, session, false)?
                );
            }
            Ok(())
        })
        .await
        .unwrap();
    store.close().await.unwrap();
}

async fn measure_catalog(store: Store, root: SessionId, children: usize) {
    use std::time::Instant;
    fn rss() -> String {
        std::fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .filter(|l| l.starts_with("VmRSS:") || l.starts_with("VmHWM:"))
            .collect::<Vec<_>>()
            .join(" ")
    }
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
    let (second, third, write) = tokio::join!(biased;
        store.open_catalog(),
        store.open_catalog(),
        async {
            let queued=Instant::now();
            let result=store.rename_session(root,"changed".into(),0,None).await;
            eprintln!("write queued behind both snapshots {:?}",queued.elapsed());
            result
        }
    );
    write.unwrap();
    eprintln!(
        "two reconnects + write {:?} {} {}",
        start.elapsed(),
        second.is_ok() && third.is_ok(),
        rss()
    );
    for opening in [first, second, third] {
        let opening = opening.unwrap();
        let rows = &opening.snapshot().sessions;
        assert_eq!(rows.len(), 10_000);
        assert_eq!(
            rows.iter()
                .filter(|r| r.session.parent_id.is_some())
                .count(),
            children
        );
        assert_eq!(
            rows.iter().map(|r| r.child_count as usize).sum::<usize>(),
            children
        );
        if children > 0 {
            assert!(rows
                .iter()
                .all(|r| matches!(r.current_step.as_ref().map(|s| &s.body),
                Some(crate::StepPreviewBody::Text { text }) if text == "answer 10")));
        }
    }
    let start = Instant::now();
    store
        .rename_session(root, "updated".into(), 1, None)
        .await
        .unwrap();
    eprintln!("rename {:?} {}", start.elapsed(), rss());

    let (ready, wait) = tokio::sync::oneshot::channel();
    let (release, hold) = std::sync::mpsc::channel();
    let reader = store.clone();
    let snapshot = tokio::spawn(async move {
        reader
            .read(move |c| {
                assert_eq!(crate::storage::get_session(c, root)?.revision, 2);
                ready.send(()).unwrap();
                hold.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(crate::storage::get_session(c, root)?.revision)
            })
            .await
    });
    wait.await.unwrap();
    let start = Instant::now();
    store
        .rename_session(root, "concurrent".into(), 2, None)
        .await
        .unwrap();
    eprintln!("rename during snapshot {:?}", start.elapsed());
    release.send(()).unwrap();
    assert_eq!(snapshot.await.unwrap().unwrap(), 2);
    store.close().await.unwrap();
}

async fn count_reads<T>(store: &Store, work: impl std::future::Future<Output = T>) -> (T, usize) {
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    thread_local! { static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
    store
        .call(|c| {
            READS.set(0);
            c.trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(|event| {
                    if let TraceEvent::Stmt(_, sql) = event {
                        let sql = sql.trim_start();
                        if sql.starts_with("SELECT") || sql.starts_with("WITH") {
                            READS.set(READS.get() + 1);
                        }
                    }
                }),
            );
            Ok(())
        })
        .await
        .unwrap();
    let result = work.await;
    let reads = store
        .call(|c| {
            c.trace_v2(TraceEventCodes::empty(), None);
            Ok(READS.get())
        })
        .await
        .unwrap();
    (result, reads)
}

#[tokio::test]
async fn archive_window_reads_visible_rows_together() {
    let (_dir, store, _) = catalog_fixture(65).await;
    store.initialize_host("fixture/model".into()).await.unwrap();
    store
        .call(|c| c.execute("UPDATE sessions SET archived=1", []).map_err(db))
        .await
        .unwrap();
    let (page, reads) = count_reads(&store, store.archived_sessions(0)).await;
    let page = page.unwrap();
    assert_eq!(page.sessions.len(), 64);
    let tail = store.archived_sessions(page.next.unwrap()).await.unwrap();
    assert_eq!(tail.sessions.len(), 1);
    assert!(tail.next.is_none());
    eprintln!("archive window reads={reads}");
    assert_eq!(reads, 1);
    store.close().await.unwrap();
}

#[tokio::test]
async fn archive_window_hides_children_unmanaged_roots_and_archived_projects() {
    let (_dir, store, root) = catalog_fixture(5).await;
    store
        .call(|c| {
            seed_catalog_history(c)?;
            c.execute("UPDATE sessions SET archived=1", [])
                .map_err(db)?;
            Ok(())
        })
        .await
        .unwrap();
    store.initialize_host("fixture/model".into()).await.unwrap();
    let project = store.session(root).await.unwrap().project_id;
    assert_eq!(store.archived_sessions(0).await.unwrap().sessions.len(), 4);
    store
        .call(|c| {
            c.execute("DELETE FROM imported_agent_creations", [])
                .map_err(db)
        })
        .await
        .unwrap();
    assert_eq!(store.archived_sessions(0).await.unwrap().sessions.len(), 3);
    store
        .update_project(project, None, true, None)
        .await
        .unwrap();
    assert!(store
        .archived_sessions(0)
        .await
        .unwrap()
        .sessions
        .is_empty());
    store.close().await.unwrap();
}

#[tokio::test]
async fn cold_watch_reads_the_selected_tail_once() {
    let (_dir, store, id) = catalog_fixture(5).await;
    store.call(seed_catalog_history).await.unwrap();
    let route: Arc<str> = "fixture/model".into();
    store.initialize_host(route.clone()).await.unwrap();
    let scope = crate::storage::session_access::scope(&store.session(id).await.unwrap());
    let (summary, reads) = count_reads(&store, store.read_session(id, route.clone())).await;
    eprintln!("cold summary reads={reads}");
    assert_eq!(reads, 3);
    let (opening, reads) = count_reads(&store, store.watch_session(scope, route)).await;
    let opening = opening.unwrap();
    assert_eq!(opening.snapshot().summary.as_ref(), Some(&summary.unwrap()));
    eprintln!("cold watch reads={reads}");
    assert!(reads <= 6);
    let (result, reads) =
        count_reads(&store, store.rename_session(id, "updated".into(), 0, None)).await;
    result.unwrap();
    eprintln!("watched rename reads={reads}");
    assert_eq!(reads, 3);
    store.close().await.unwrap();
}

#[tokio::test]
async fn catalog_rename_reads_only_the_target_and_notifies_both_windows() {
    use crate::session_publication::{CatalogEvent, Delivery};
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
            let (result, reads) = count_reads(
                &store,
                store.rename_session(root, format!("title {revision}"), revision, None),
            )
            .await;
            result.unwrap();
            eprintln!(
                "sessions={count} observers={} rename={reads}",
                windows.len()
            );
            assert!(reads <= 3, "{count} sessions required {reads} queries");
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
async fn catalog_shares_two_queries_across_adjacent_opens_and_stops_at_a_write() {
    use crate::session_publication::{CatalogEvent, Delivery};
    let (_dir, store, id) = catalog_fixture(65).await;
    store.initialize_host("fixture/model".into()).await.unwrap();
    let (initial, reads) = count_reads(&store, store.open_catalog()).await;
    let initial = initial.unwrap();
    assert_eq!(reads, 2);
    // Keep the original subscription alive to exercise shared WAL reads.
    // Hold the writer until both opens, the edit and a third open are queued.
    let (resume, paused) = std::sync::mpsc::channel();
    let (barrier, first, second, write, third, ()) = tokio::join!(biased;
        store.call(move |_| paused.recv().map_err(db)),
        store.open_catalog(),
        store.open_catalog(),
        store.rename_session(id, "edited".into(), 0, None),
        store.open_catalog(),
        async { resume.send(()).unwrap() },
    );
    barrier.unwrap();
    drop(initial);
    write.unwrap();
    let (first, second, third) = (first.unwrap(), second.unwrap(), third.unwrap());
    assert_ne!(first.snapshot().watch_id, second.snapshot().watch_id);
    assert!(Arc::ptr_eq(
        &first.snapshot().sessions,
        &second.snapshot().sessions
    ));
    assert!(Arc::ptr_eq(&first.snapshot().bots, &second.snapshot().bots));
    assert!(!Arc::ptr_eq(
        &first.snapshot().sessions,
        &third.snapshot().sessions
    ));
    for (opening, expected) in [(first, 0), (second, 0), (third, 1)] {
        let revision = opening
            .snapshot()
            .sessions
            .iter()
            .find(|r| r.session.id == id)
            .unwrap()
            .session
            .revision;
        assert_eq!(revision, expected);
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
        }
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), watch.recv())
                .await
                .is_err()
        );
    }
    store.close().await.unwrap();
}

// Saturate this test's blocking pool. The writer must commit independently,
// while the catalog's pinned SQLite snapshot waits to read its sessions.
fn with_paused_reader(test: impl AsyncFnOnce(std::sync::mpsc::Sender<()>)) {
    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let (release, hold) = std::sync::mpsc::channel();
            let blocked = tokio::task::spawn_blocking(move || {
                hold.recv_timeout(Duration::from_secs(10)).unwrap();
            });
            test(release).await;
            blocked.await.unwrap();
        });
}

#[test]
fn reconnect_preserves_the_cut_after_the_last_old_window_closes() {
    use crate::session_publication::{CatalogEvent, Delivery};
    with_paused_reader(async |release| {
        let (_dir, store, id) = catalog_fixture(1).await;
        store.initialize_host("fixture/model".into()).await.unwrap();
        let old = store.open_catalog().await.unwrap();
        let (a, b, ()) = tokio::join!(biased;
            store.open_catalog(),
            store.open_catalog(),
            async {
                // Pass registration on the writer before the old receiver closes.
                store.call(|_| Ok(())).await.unwrap();
                drop(old);
                store.rename_session(id, "edited".into(), 0, None).await.unwrap();
                store.archive_session(id, true, 1).await.unwrap();
                release.send(()).unwrap();
            }
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        for opening in [a, b] {
            let row = &opening.snapshot().sessions[0].session;
            assert_eq!(row.revision, 0);
            assert!(!row.archived);
            let mut watch = opening.start_after_snapshot();
            for seq in [1, 2] {
                let Some(Delivery::Batch(batch)) =
                    tokio::time::timeout(Duration::from_secs(1), watch.recv())
                        .await
                        .unwrap()
                else {
                    panic!("lost catalog change")
                };
                assert_eq!(batch.seq, seq);
                let CatalogEvent::SessionsUpdated { sessions, removed } = &batch.events[0] else {
                    panic!("expected a session update");
                };
                if seq == 1 {
                    assert_eq!(sessions[0].session.title.as_deref(), Some("edited"));
                } else {
                    assert_eq!(removed, &[id]);
                }
            }
        }
        assert!(store
            .open_catalog()
            .await
            .unwrap()
            .snapshot()
            .sessions
            .is_empty());
        store.close().await.unwrap();
    });
}

#[test]
fn reconnect_uses_live_text_and_stop_state_from_registration() {
    use crate::session_publication::SessionStatus;
    with_paused_reader(async |release| {
        let (_dir, store, id) = catalog_fixture(1).await;
        store.initialize_host("fixture/model".into()).await.unwrap();
        let old = store.open_catalog().await.unwrap();
        let scope = crate::storage::session_access::scope(&old.snapshot().sessions[0].session);
        let output = ItemId::new();
        let execution = store
            .with_session(scope, move |c, owner| {
                let input = ItemId::new();
                owner.send_text(c, scope, input, ash_core::InputMode::Followup, "hello")?;
                let (execution, claimed) = owner.start_authorized(c, scope, input)?;
                owner.accept_engine_input(c, execution, claimed.position)?;
                owner.start_assistant_text(c, execution, output, "before")?;
                Ok(execution)
            })
            .await
            .unwrap();
        store.control.write().scopes.insert(id);
        let (opening, ()) = tokio::join!(biased;
            store.open_catalog(),
            async {
                store.with_session(scope, move |_, owner| {
                    owner.append_assistant_delta(execution, output, 6, " after")
                }).await.unwrap();
                store.control.write().scopes.remove(&id);
                release.send(()).unwrap();
            }
        );
        let before = opening.unwrap();
        let after = store.open_catalog().await.unwrap();
        for (opening, status, expected) in [
            (before, SessionStatus::Stopping, "before"),
            (after, SessionStatus::Running, "before after"),
        ] {
            let summary = &opening.snapshot().sessions[0];
            assert_eq!(summary.status, status);
            assert!(matches!(&summary.current_step, Some(crate::StepPreview {
                    body: crate::StepPreviewBody::Text { text }, ..
                }) if text == expected));
        }
        store.close().await.unwrap();
    });
}

#[test]
fn reconnect_rejects_an_overflowed_mailbox_and_can_start_again() {
    with_paused_reader(async |release| {
        let (_dir, store, id) = catalog_fixture(1).await;
        store.initialize_host("fixture/model".into()).await.unwrap();
        let old = store.open_catalog().await.unwrap();
        let (opening, ()) = tokio::join!(biased;
            store.open_catalog(),
            async {
                // Pass registration on the writer before the old receiver closes.
                store.call(|_| Ok(())).await.unwrap();
                drop(old);
                for revision in 0..17 {
                    store.rename_session(id, revision.to_string(), revision, None).await.unwrap();
                }
                release.send(()).unwrap();
            }
        );
        assert!(matches!(opening, Err(AshError::App(AppError::Overloaded))));
        let fresh = store.open_catalog().await.unwrap();
        assert_eq!(fresh.snapshot().sessions[0].session.revision, 17);
        store.close().await.unwrap();
    });
}

#[test]
fn shutdown_rejects_a_reconnect_waiting_to_read_its_sessions() {
    with_paused_reader(async |release| {
        let (_dir, store, _) = catalog_fixture(1).await;
        store.initialize_host("fixture/model".into()).await.unwrap();
        let _old = store.open_catalog().await.unwrap();
        let (opening, closed, ()) = tokio::join!(biased;
            store.open_catalog(),
            async {
                store.call(|_| Ok(())).await.unwrap();
                store.close().await
            },
            async {
                store.sender.closed().await;
                release.send(()).unwrap();
            }
        );
        assert!(matches!(
            opening,
            Err(AshError::App(AppError::StorageUnavailable))
        ));
        closed.unwrap();
    });
}

#[tokio::test]
async fn failed_reconnect_releases_its_watch_without_invalidating_the_original() {
    let (_dir, store, id) = catalog_fixture(1).await;
    store.initialize_host("fixture/model".into()).await.unwrap();
    let mut old = store.open_catalog().await.unwrap().start_after_snapshot();
    let usage = store
        .call(|c| {
            let usage: String = c
                .query_row("SELECT usage FROM sessions", [], |r| r.get(0))
                .map_err(db)?;
            c.execute("UPDATE sessions SET usage='{}'", [])
                .map_err(db)?;
            Ok(usage)
        })
        .await
        .unwrap();
    assert!(matches!(
        store.open_catalog().await,
        Err(AshError::Storage(_))
    ));
    store
        .call(move |c| {
            c.execute("UPDATE sessions SET usage=?1", [usage])
                .map_err(db)
        })
        .await
        .unwrap();
    store
        .rename_session(id, "ok".into(), 0, None)
        .await
        .unwrap();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(1), old.recv())
            .await
            .unwrap(),
        Some(crate::session_publication::Delivery::Batch(_))
    ));
    drop(old);
    assert!(!store
        .writer_call(|_, writer| Ok(writer.catalog()?.observed()))
        .await
        .unwrap());
    store.close().await.unwrap();
}

#[tokio::test]
async fn child_watch_tracks_parent_changes_without_a_catalog_subscription() {
    use crate::session_publication::{Delivery, Event};
    let (_dir, store, _) = catalog_fixture(5).await;
    store.call(seed_catalog_history).await.unwrap();
    store.initialize_host("fixture/model".into()).await.unwrap();
    let (scope, parent) = store
        .read(|c| {
            c.query_row(
                "SELECT id,selected_branch_id,parent_id FROM sessions WHERE parent_id IS NOT NULL",
                [],
                |row| {
                    Ok((
                        BranchScope {
                            session_id: id(row, "id")?,
                            branch_id: id(row, "selected_branch_id")?,
                        },
                        id(row, "parent_id")?,
                    ))
                },
            )
            .map_err(db)
        })
        .await
        .unwrap();
    let mut child = store
        .watch_session(scope, "fixture/model".into())
        .await
        .unwrap()
        .start_after_snapshot();
    store
        .rename_session(parent, "renamed".into(), 0, None)
        .await
        .unwrap();
    store.archive_session(parent, true, 1).await.unwrap();
    store.archive_session(parent, false, 2).await.unwrap();
    for revision in [Some(1), None, Some(3)] {
        let Some(Delivery::Batch(batch)) =
            tokio::time::timeout(std::time::Duration::from_secs(2), child.recv())
                .await
                .unwrap()
        else {
            panic!("missing member update");
        };
        let [Event::MembersUpdated(members)] = batch.events.as_ref() else {
            panic!("expected a single member update");
        };
        assert_eq!(members.len(), usize::from(revision.is_some()));
        if let Some(revision) = revision {
            assert_eq!(members[0].session.id, parent);
            assert_eq!(members[0].session.revision, revision);
            assert_eq!(members[0].session.title.as_deref(), Some("renamed"));
        }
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

#[tokio::test]
async fn history_reads_the_committed_authorization_while_the_writer_is_busy() {
    use crate::session::{HistoryCut, HistoryDirection, HistoryRead};
    let (_dir, store, id) = catalog_fixture(1).await;
    store.initialize_host("fixture/model".into()).await.unwrap();
    let opening = store.open_catalog().await.unwrap();
    let scope = crate::storage::session_access::scope(&opening.snapshot().sessions[0].session);
    let history = |scope| {
        store.history(
            scope,
            "fixture/model".into(),
            HistoryRead {
                cut: HistoryCut::Head,
                direction: HistoryDirection::Recent,
                limit: 10,
            },
        )
    };
    let (ready, wait) = tokio::sync::oneshot::channel();
    let (release, hold) = std::sync::mpsc::channel();
    let writer = store.clone();
    let task = tokio::spawn(async move {
        writer
            .call(move |c| {
                let tx = c.transaction().map_err(db)?;
                tx.execute(
                    "UPDATE sessions SET archived=1 WHERE id=?1",
                    [id.to_string()],
                )
                .map_err(db)?;
                ready.send(()).unwrap();
                hold.recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                tx.commit().map_err(db)
            })
            .await
            .unwrap();
    });
    wait.await.unwrap();
    let cursor = crate::session::QueueCursor {
        branch_id: scope.branch_id,
        version: 0,
        order: ash_core::QueueOrder(0),
    };
    let result = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        let page = history(scope).await.unwrap();
        let queue = store
            .queue_page(scope, "fixture/model".into(), cursor, 0)
            .await
            .unwrap();
        assert!(queue.entries.is_empty());
        assert!(matches!(
            store
                .queue_page(scope, "fixture/model".into(), cursor, 1)
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        assert!(matches!(
            store
                .copy_target(scope, "fixture/model".into(), ItemId::new())
                .await,
            Err(AshError::App(AppError::NotFound))
        ));
        assert!(matches!(
            store
                .read_attachment(id, None, ItemId::new(), 0, "fixture/model".into())
                .await,
            Err(AshError::App(AppError::NotFound))
        ));
        page
    })
    .await;
    release.send(()).unwrap();
    task.await.unwrap();
    assert!(result.unwrap().items.is_empty());
    assert!(matches!(
        store
            .queue_page(scope, "fixture/model".into(), cursor, 0)
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    assert!(matches!(
        store
            .copy_target(scope, "fixture/model".into(), ItemId::new())
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    assert!(matches!(
        store
            .read_attachment(id, None, ItemId::new(), 0, "fixture/model".into())
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    assert!(matches!(
        history(scope).await,
        Err(AshError::App(AppError::Forbidden))
    ));
    assert!(matches!(
        history(BranchScope {
            branch_id: BranchId::new(),
            ..scope
        })
        .await,
        Err(AshError::App(AppError::Conflict))
    ));
    store.close().await.unwrap();
}

#[tokio::test]
async fn catalog_preview_uses_the_inherited_cut_in_long_history() {
    let (_dir, store, root) = catalog_fixture(1).await;
    fn seed_history(c: &mut Connection, root: SessionId) -> Result<ItemId> {
        let tx = c.transaction().map_err(db)?;
        let session = super::super::get_session(&tx, root)?;
        let parent = BranchId::new().to_string();
        let selected = session.selected_branch_id.to_string();
        let id = root.to_string();
        tx.execute(
            "INSERT INTO branches(id,session_id) VALUES(?1,?2)",
            [&parent, &id],
        )
        .map_err(db)?;
        let span = uuid::Uuid::new_v4().to_string();
        let child = uuid::Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO history_spans VALUES(?1,?2,?3,1,10001,NULL,NULL)",
            [&span, &id, &parent],
        )
        .map_err(db)?;
        let expected = ItemId::new();
        {
            let mut insert=tx.prepare("INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview) VALUES(?1,?2,?3,?4,'message','public',?5,?5)").map_err(db)?;
            for i in 1..=10_001 {
                let item = if i == 10_000 { expected } else { ItemId::new() };
                let body=serde_json::json!({"source":"assistant","text":format!("answer {i}"),"truncated":false,"incomplete":false}).to_string();
                insert
                    .execute(params![item.to_string(), id, parent, i, body])
                    .map_err(db)?;
            }
        }
        tx.execute(
            "INSERT INTO history_spans VALUES(?1,?2,?3,10001,10002,?4,10000)",
            [&child, &id, &selected, &span],
        )
        .map_err(db)?;
        tx.execute("INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview) VALUES(?1,?2,?3,10001,'message','public',?4,?4)",params![ItemId::new().to_string(),id,selected,r#"{"source":"user","text":"new question"}"#]).map_err(db)?;
        tx.execute(
            "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview)
             VALUES(?1,?2,?3,10002,'message','private',?4,?4)",
            params![
                ItemId::new().to_string(),
                id,
                selected,
                r#"{"source":"assistant","text":"private"}"#
            ],
        )
        .map_err(db)?;
        for (branch, head, position) in [(&parent, &span, 10001), (&selected, &child, 10002)] {
            tx.execute(
                "UPDATE branches SET head_span_id=?2,head_position=?3,history_head=?3,next_position=?3+1 WHERE id=?1",
                params![branch,head,position],
            ).map_err(db)?;
        }
        tx.commit().map_err(db)?;
        Ok(expected)
    }
    let expected = store.call(move |c| seed_history(c, root)).await.unwrap();
    store.initialize_host("fixture/model".into()).await.unwrap();
    let start = std::time::Instant::now();
    let catalog = store.open_catalog().await.unwrap();
    eprintln!("inherited preview {:?}", start.elapsed());
    assert_eq!(
        catalog.snapshot().sessions[0]
            .current_step
            .as_ref()
            .unwrap()
            .id,
        expected
    );
    store.close().await.unwrap();
}
