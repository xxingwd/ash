use super::super::version;
use super::*;
use crate::{ScheduleAction, ScheduleConfig, ScheduleTrigger};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn seed(dir: &Path, version: i64) -> Connection {
    let path = dir.join("ash.sqlite3");
    historical(version)
        .unwrap()
        .backup(rusqlite::MAIN_DB, &path, None)
        .unwrap();
    Connection::open(path).unwrap()
}

fn backups(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("ash.before-")
        })
        .collect()
}

fn number(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |row| row.get(0)).unwrap()
}

#[test]
fn upgrades_each_supported_version_once_and_keeps_a_readable_backup() {
    for from in BASE..SCHEMA_VERSION {
        let dir = tempfile::tempdir().unwrap();
        let c = seed(dir.path(), from);
        c.execute("INSERT INTO preferences VALUES('example','unchanged')", [])
            .unwrap();
        drop(c);
        for _ in 0..2 {
            let lock = LockedDirectory::acquire(dir.path()).unwrap();
            let opened = lock.open_database().unwrap();
            assert_eq!(version(&opened).unwrap(), SCHEMA_VERSION);
            verify_layout(&opened).unwrap();
            assert_eq!(
                number(
                    &opened,
                    "SELECT count(*) FROM preferences WHERE value='unchanged'"
                ),
                1
            );
        }
        let files = backups(dir.path());
        assert_eq!(files.len(), 1);
        let saved = Connection::open(&files[0]).unwrap();
        assert_eq!(version(&saved).unwrap(), from);
        verify_source(&saved, from).unwrap();
        assert_eq!(
            number(
                &saved,
                "SELECT count(*) FROM preferences WHERE value='unchanged'"
            ),
            1
        );
    }
}

fn seed_root(c: &Connection) {
    c.execute_batch("BEGIN;
        INSERT INTO projects(id,directory) VALUES('p','/example');
        INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at,usage)
            VALUES('s','p','s','b','bot','{}','1','1','{}');
        INSERT INTO branches(id,session_id) VALUES('b','s');
        INSERT INTO session_workspaces(session_id,project_id) VALUES('s','p');
        COMMIT;").unwrap();
}

fn seed_bot(c: &Connection) {
    seed_root(c);
    c.execute(
        "INSERT INTO bots(session_id,enabled,creation_spec) VALUES('s',1,'{}')",
        [],
    )
    .unwrap();
}

#[test]
fn existing_worktrees_keep_their_binding_without_an_explicit_base() {
    let dir = tempfile::tempdir().unwrap();
    let old = seed(dir.path(), 61);
    seed_root(&old);
    old.execute(
        "UPDATE session_workspaces SET git_branch='feature',worktree='/worktree'",
        [],
    )
    .unwrap();
    drop(old);
    let lock = LockedDirectory::acquire(dir.path()).unwrap();
    let c = lock.open_database().unwrap();
    assert_eq!(
        number(
            &c,
            "SELECT count(*) FROM session_workspaces
        WHERE git_branch='feature' AND worktree='/worktree' AND git_base IS NULL"
        ),
        1
    );
}

#[test]
fn old_start_receipts_stay_unset_even_if_the_session_has_a_child_model() {
    let dir = tempfile::tempdir().unwrap();
    let old = seed(dir.path(), 60);
    seed_root(&old);
    old.execute_batch(
        "INSERT INTO items(id,session_id,branch_id,kind,visibility,body,preview)
        VALUES('i','s','b','message','public','{}','{}');
        INSERT INTO session_starts VALUES('s','p','test/main','b','i');
        INSERT INTO session_child_models VALUES('s','test/other');",
    )
    .unwrap();
    drop(old);
    let lock = LockedDirectory::acquire(dir.path()).unwrap();
    let c = lock.open_database().unwrap();
    assert_eq!(
        number(
            &c,
            "SELECT count(*) FROM session_starts r JOIN session_child_models m USING(session_id)
        WHERE r.input_item_id='i' AND r.child_model IS NULL AND m.model='test/other'"
        ),
        1
    );
}

#[test]
fn migrates_plugin_documents_schedules_and_workspaces_from_wal() {
    let dir = tempfile::tempdir().unwrap();
    let old = seed(dir.path(), BASE);
    seed_bot(&old);
    old.execute_batch(r#"PRAGMA journal_mode=WAL;
        INSERT INTO plugin_state VALUES('s','task',7,'[{"id":1,"title":"one"},{"id":2,"title":"two"}]');
        INSERT INTO plugin_state VALUES('s','custom',3,'{"color":"red"}');
        INSERT INTO bot_schedules VALUES('prompt','s',
          '{"name":"ping","enabled":true,"interval_seconds":5,"action":{"kind":"prompt","prompt":"check"}}',100,4);
        INSERT INTO bot_schedules VALUES('bash','s',
          '{"name":"old","enabled":true,"interval_seconds":20,"action":{"kind":"script","script":"echo \"hi\"\nexit 0","notify":"inject","timeout_seconds":null}}',110,6);
        INSERT INTO bot_schedule_runs(schedule_id,scheduled_at,finished_at,result,stdout)
          VALUES('bash',10,20,'{}','history');"#).unwrap();
    let lock = LockedDirectory::acquire(dir.path()).unwrap();
    let c = lock.open_database().unwrap();
    let states = "SELECT count(*) FROM plugin_state p JOIN plugin_scopes s ON p.scope=s.id
        WHERE s.session_id='s' AND shared=1 AND ((plugin='task' AND revision=7 AND key IN ('0000000001','0000000002'))
        OR (plugin='custom' AND revision=3 AND key='state' AND body->>'$.color'='red'))";
    assert_eq!(number(&c, states), 3);
    let binding = "SELECT count(*) FROM session_workspaces
        WHERE session_id='s' AND project_id='p' AND git_branch IS NULL AND worktree IS NULL";
    assert_eq!(number(&c, binding), 1);
    assert_eq!(
        number(
            &c,
            "SELECT count(*) FROM bot_schedule_runs WHERE schedule_id='bash' AND stdout='history'"
        ),
        1
    );
    let config = |id| {
        let json: String = c
            .query_row(
                "SELECT config FROM bot_schedules WHERE id=? AND code_state='{}'",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str::<ScheduleConfig>(&json).unwrap()
    };
    let prompt = config("prompt");
    assert!(prompt.enabled);
    assert_eq!(prompt.trigger, ScheduleTrigger::Interval { seconds: 5 });
    assert_eq!(
        prompt.action,
        ScheduleAction::Prompt {
            prompt: "check".into()
        }
    );
    assert_eq!(
        number(
            &c,
            "SELECT next_at FROM bot_schedules WHERE id='prompt' AND revision=4"
        ),
        100
    );
    let bash = config("bash");
    assert!(!bash.enabled);
    let ScheduleAction::Code {
        code,
        timeout_seconds,
    } = bash.action
    else {
        panic!("expected Code Mode")
    };
    assert_eq!(timeout_seconds, 30);
    assert!(code.contains(r#"cmd: "echo \"hi\"\nexit 0""#), "{code}");
    assert!(code.contains("notify=inject, timeout=null"));
    let saved = Connection::open(&backups(dir.path())[0]).unwrap();
    let original_scripts = "SELECT count(*) FROM bot_schedules
        WHERE config->>'$.action.kind'='script' AND config->>'$.enabled'";
    assert_eq!(number(&saved, original_scripts), 1);
}

#[test]
fn bad_schedule_rolls_back_all_prior_steps_and_allows_retry() {
    let dir = tempfile::tempdir().unwrap();
    let c = seed(dir.path(), BASE);
    seed_bot(&c);
    c.execute_batch(
        "INSERT INTO plugin_state VALUES('s','custom',2,'{}');
                     INSERT INTO bot_schedules VALUES('broken','s','{}',123,1);",
    )
    .unwrap();
    drop(c);
    let lock = LockedDirectory::acquire(dir.path()).unwrap();
    assert!(matches!(
        lock.open_database(),
        Err(DatabaseError::Migration { target: 56, .. })
    ));
    let c = Connection::open(dir.path().join("ash.sqlite3")).unwrap();
    assert_eq!(version(&c).unwrap(), BASE);
    verify_source(&c, BASE).unwrap();
    assert_eq!(
        number(&c, "SELECT revision FROM plugin_state WHERE root_id='s'"),
        2
    );
    assert_eq!(
        number(&c, "SELECT next_at FROM bot_schedules WHERE id='broken'"),
        123
    );
    assert!(backups(dir.path()).is_empty());
    c.execute("DELETE FROM bot_schedules WHERE id='broken'", [])
        .unwrap();
    drop(c);
    verify_layout(&lock.open_database().unwrap()).unwrap();
}

#[test]
fn rejects_a_dangling_foreign_key_before_committing_the_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let c = seed(dir.path(), 58);
    c.execute_batch(
        "PRAGMA foreign_keys=OFF;
        INSERT INTO bot_allowed_projects VALUES('missing-bot','missing-project');",
    )
    .unwrap();
    drop(c);
    let lock = LockedDirectory::acquire(dir.path()).unwrap();
    assert!(matches!(
        lock.open_database(),
        Err(DatabaseError::ForeignKeys)
    ));
    let unchanged = lock.open_read_only().unwrap();
    assert_eq!(version(&unchanged).unwrap(), 58);
    verify_source(&unchanged, 58).unwrap();
    assert!(backups(dir.path()).is_empty());
}
