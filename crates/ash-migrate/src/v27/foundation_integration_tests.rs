use super::{fixture::SourceFixture, inspect, tests::facts};
use ash_core::{BranchId, SessionId};
use rusqlite::params;

#[test]
fn base_columns_and_independent_workspace_bindings_roundtrip_without_reconstruction() {
    let dir = tempfile::tempdir().unwrap();
    let source = SourceFixture::new(dir.path());
    let resource = ash_core::ProjectId::new();
    source
        .db
        .execute(
            "UPDATE projects SET sort_order=-17,archived=1 WHERE id=?1",
            [source.project.to_string()],
        )
        .unwrap();
    source.db.execute("INSERT INTO projects(id,directory,name,archived,sort_order) VALUES(?1,'/not-opened-by-inspection','PRIVATE_RESOURCE',1,42)", [resource.to_string()]).unwrap();
    source
        .db
        .execute(
            "UPDATE session_workspaces SET project_id=?1 WHERE session_id=?2",
            params![resource.to_string(), source.root.to_string()],
        )
        .unwrap();
    source
        .db
        .execute(
            "INSERT INTO preferences(key,value) VALUES(?1,?2)",
            params![
                "unknown.future.key",
                "PRIVATE_VALUE\0not JSON\nkept verbatim"
            ],
        )
        .unwrap();
    drop(source);
    let before = facts(dir.path());
    let report = inspect(dir.path()).unwrap();
    assert_eq!(report.target_projects, 2);
    assert_eq!(report.target_sessions, 1);
    assert_eq!(report.target_workspaces, 1);
    assert_eq!(report.target_preferences, 1);
    assert!(report.unconverted_domains.is_empty());
    assert!(report.target_storage_verified);
    assert!(!report.apply_supported);
    assert!(!serde_json::to_string(&report).unwrap().contains("PRIVATE_"));
    assert_eq!(facts(dir.path()), before);
}

#[test]
fn parents_need_not_sort_before_children_and_deleted_copy_origin_is_not_a_foreign_key() {
    let dir = tempfile::tempdir().unwrap();
    let source = SourceFixture::new(dir.path());
    let owner = source.root;
    let child = SessionId::from(uuid::Uuid::from_u128(1));
    source.session(child, Some(owner), owner, BranchId::new(), None);
    let copy = SessionId::new();
    let origin = serde_json::to_string(&crate::Origin { session_id: owner }).unwrap();
    source.session(copy, None, copy, BranchId::new(), Some(&origin));
    source
        .db
        .execute("DELETE FROM sessions WHERE id=?1", [child.to_string()])
        .unwrap();
    source
        .db
        .execute("DELETE FROM sessions WHERE id=?1", [owner.to_string()])
        .unwrap();
    let actual: String = source
        .db
        .query_row(
            "SELECT origin FROM sessions WHERE id=?1",
            [copy.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<crate::Origin>(&actual).unwrap(),
        crate::Origin { session_id: owner }
    );
    drop(source);
    let before = facts(dir.path());
    let report = inspect(dir.path()).unwrap();
    assert_eq!(report.target_sessions, 1);
    assert!(report.target_storage_verified);
    assert_eq!(facts(dir.path()), before);
}

#[test]
fn original_private_json_and_parent_order_are_preserved_in_the_target_columns() {
    let dir = tempfile::tempdir().unwrap();
    let source = SourceFixture::new(dir.path());
    let child = SessionId::from(uuid::Uuid::from_u128(1));
    source.session(child, Some(source.root), source.root, BranchId::new(), None);
    let origin = format!(
        "{{\n  \"session_id\":\"{}\", \"future_private_provenance\":\"PRIVATE_ORIGIN\"\n}}",
        SessionId::new()
    );
    source
        .db
        .execute(
            "UPDATE sessions SET origin=?1 WHERE id=?2",
            params![origin, source.root.to_string()],
        )
        .unwrap();
    drop(source);
    let before = facts(dir.path());
    let report = inspect(dir.path()).unwrap();
    assert_eq!(report.target_sessions, 2);
    assert!(report.target_storage_verified);
    assert!(!serde_json::to_string(&report)
        .unwrap()
        .contains("PRIVATE_ORIGIN"));
    assert_eq!(facts(dir.path()), before);
}
