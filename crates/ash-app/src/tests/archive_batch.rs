use super::*;
use crate::SessionArchiveTarget;

#[tokio::test]
async fn archive_batch_rolls_back_all_sessions_when_commit_fails() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let first = store_root(&store, dir.path()).await;
    let second = store_root(&store, dir.path()).await;
    let before = [
        store.session(first).await.unwrap(),
        store.session(second).await.unwrap(),
    ];
    store
        .call(move |c| {
            c.execute_batch(&format!(
                "CREATE TABLE reject_batch (
                    session_id TEXT REFERENCES sessions(id) DEFERRABLE INITIALLY DEFERRED
                );
                CREATE TRIGGER reject_second_archive AFTER UPDATE OF archived ON sessions
                WHEN NEW.id='{second}' AND NEW.archived=1
                BEGIN INSERT INTO reject_batch VALUES ('missing session'); END;"
            ))
            .map_err(|error| AshError::Storage(error.into()))
        })
        .await
        .unwrap();

    let result = store
        .archive_sessions(
            before[0].project_id,
            before
                .iter()
                .map(|session| SessionArchiveTarget {
                    session_id: session.id,
                    expected_revision: session.revision,
                })
                .collect(),
            None,
        )
        .await;

    assert!(
        matches!(result, Err(AshError::Storage(error)) if error.to_string().contains("FOREIGN KEY constraint failed"))
    );
    assert_eq!(
        [
            store.session(first).await.unwrap(),
            store.session(second).await.unwrap(),
        ],
        before
    );
    store.close().await.unwrap();
}
