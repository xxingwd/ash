//! Normalize a copied Turn/Item database without invoking the App or recovering work.

use rusqlite::{Connection, TransactionBehavior};
use std::collections::BTreeMap;

pub(crate) const TARGET_VERSION: i64 = 35;

// Frozen fresh schema for v35; historical steps must not read a later version's DDL.
pub(super) const SCHEMA: &str = concat!(
    include_str!("v35/base.sql"),
    include_str!("v35/turn_storage.sql"),
    include_str!("v35/turn_branch_storage.sql"),
    include_str!("v35/workspaces.sql"),
    include_str!("v35/creation_storage.sql"),
    include_str!("v35/bot_turn_storage.sql"),
    include_str!("v35/bot_thread_storage.sql"),
);

#[cfg(test)]
const BASE: &str = concat!(
    include_str!("v27/storage/base.sql"),
    include_str!("v27/turn_storage.sql"),
    include_str!("v27/turn_branch_storage.sql"),
    include_str!("v27/storage/workspaces.sql"),
    include_str!("v27/creation_storage.sql"),
    include_str!("v27/bot_turn_storage.sql"),
    "COMMIT;"
);
const THREADS: &str = include_str!("v27/bot_thread_storage.sql");
const CREDENTIALS: &str = "CREATE TABLE channel_credentials(
    account_id TEXT PRIMARY KEY,
    secret TEXT NOT NULL,
    version TEXT NOT NULL
);";
const EMPTY_LEGACY_ACCOUNTS: &str = "CREATE TABLE bot_auto_accounts (
    account_id TEXT PRIMARY KEY,
    bot_id TEXT NOT NULL REFERENCES bots(session_id) ON DELETE CASCADE,
    transport TEXT NOT NULL CHECK(json_valid(transport))
)";
const ORDER_COLUMN: &str = "rowid_ordered INTEGER NOT NULL DEFAULT 0 CHECK(rowid_ordered IN (0,1))";
const ADD_ORDER: &str =
    "ALTER TABLE branches ADD COLUMN rowid_ordered INTEGER NOT NULL DEFAULT 0 CHECK(rowid_ordered IN (0,1));";
const TURN_INDEXES: &str = "CREATE INDEX IF NOT EXISTS turns_session_order ON turns(session_id);
    CREATE INDEX IF NOT EXISTS turns_branch_state ON turns(session_id,branch_id,state_kind);";

#[derive(Debug, thiserror::Error)]
pub(crate) enum UpgradeError {
    #[error("schema {0} is not a supported Turn/Item source (expected 28–34)")]
    Version(i64),
    #[error("source does not match a supported Turn/Item schema")]
    Schema,
    #[error("source facts fail integrity or foreign-key checks")]
    Integrity,
    #[error("a Bot creation record cannot be represented in the current schema")]
    BotCreationSpec,
    #[error("could not upgrade the copied Turn/Item database")]
    Database(#[from] rusqlite::Error),
}

pub(super) type Objects = BTreeMap<String, (String, String)>;

/// Upgrade a private candidate in a single transaction. Running and sending
/// facts are retained for normal runtime recovery after migration.
pub(crate) fn upgrade(candidate: &mut Connection) -> Result<(), UpgradeError> {
    candidate.pragma_update(None, "foreign_keys", true)?;
    let tx = candidate.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version = tx.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?;
    if !(28..TARGET_VERSION).contains(&version) {
        return Err(UpgradeError::Version(version));
    }

    let (target, without_order, with_altered_order) = reference_catalogs()?;
    let source = objects(&tx)?;
    let has_allowlist = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_xinfo('bot_channel_accounts') WHERE name='allowed_senders')",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    validate_catalog(
        &source,
        &target,
        &without_order,
        &with_altered_order,
        has_allowlist,
        version,
    )?;
    validate_integrity(&tx)?;
    if version == 34 && has_channel_allowlists(&tx)? {
        return Err(UpgradeError::Schema);
    }

    // Remove obsolete views before ALTER TABLE so their retired-column
    // dependencies can't block the change. No channel routing facts are dropped.
    tx.execute_batch(
        "DROP VIEW IF EXISTS bot_account_thread_senders;
         DROP VIEW IF EXISTS bot_channel_policies;
         DROP VIEW IF EXISTS bot_private_channel_inputs;
         DROP TRIGGER IF EXISTS channel_credentials_prune;",
    )?;
    if has_allowlist {
        tx.execute_batch("ALTER TABLE bot_channel_accounts DROP COLUMN allowed_senders;")?;
    }
    // The retired table holds only QQ policy, not accounts, cursors or routes.
    // Its shape must not hide a different table behind this recognized name.
    if source.contains_key("bot_qq_chat_scope") {
        validate_qq_scope_table(&tx)?;
    }
    if source.contains_key("bot_auto_accounts") {
        let empty = tx.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM bot_auto_accounts)",
            [],
            |r| r.get::<_, bool>(0),
        )?;
        if !empty {
            return Err(UpgradeError::Schema);
        }
        tx.execute_batch("DROP TABLE bot_auto_accounts;")?;
    }
    tx.execute_batch(THREADS)?;
    if !source.contains_key("channel_credentials") {
        tx.execute_batch(CREDENTIALS)?;
    }
    tx.execute_batch(TURN_INDEXES)?;
    if source.get("branches") == without_order.get("branches") {
        tx.execute_batch(ADD_ORDER)?;
        tx.execute_batch(REBUILD_ORDER)?;
    }
    tx.execute_batch(
        "UPDATE channels SET config=json_remove(config,'$.allowed_senders',
             '$.transport.app_secret_env','$.transport.bot_token_env')
         WHERE json_type(config,'$.allowed_senders') IS NOT NULL
            OR json_type(config,'$.transport.app_secret_env') IS NOT NULL
            OR json_type(config,'$.transport.bot_token_env') IS NOT NULL;
         UPDATE bot_channel_accounts SET transport=json_remove(transport,'$.app_secret_env','$.bot_token_env')
         WHERE json_type(transport,'$.app_secret_env') IS NOT NULL
            OR json_type(transport,'$.bot_token_env') IS NOT NULL;",
    )?;
    crate::bot_specs::normalize(&tx)?;
    validate_catalog(
        &objects(&tx)?,
        &target,
        &without_order,
        &with_altered_order,
        false,
        TARGET_VERSION,
    )?;
    validate_integrity(&tx)?;
    tx.pragma_update(None, "user_version", TARGET_VERSION)?;
    tx.commit()?;
    Ok(())
}

/// Verify that a database labeled current actually has a supported schema 35 layout.
pub(crate) fn verify_current(candidate: &Connection) -> Result<(), UpgradeError> {
    let version = candidate.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?;
    if version != TARGET_VERSION {
        return Err(UpgradeError::Schema);
    }
    verify_layout(candidate)?;
    verify_facts(candidate)
}

pub(super) fn verify_facts(candidate: &Connection) -> Result<(), UpgradeError> {
    if has_channel_allowlists(candidate)? || candidate.query_row(
        "SELECT EXISTS(SELECT 1 FROM channels WHERE json_type(config,'$.transport.app_secret_env') IS NOT NULL
                     OR json_type(config,'$.transport.bot_token_env') IS NOT NULL)
             OR EXISTS(SELECT 1 FROM bot_channel_accounts WHERE json_type(transport,'$.app_secret_env') IS NOT NULL
                     OR json_type(transport,'$.bot_token_env') IS NOT NULL)",
        [], |row| row.get::<_, bool>(0),
    )? {
        return Err(UpgradeError::Schema);
    }
    crate::bot_specs::verify(candidate)
}

/// Check the version and catalog without scanning the contents on every startup.
pub(super) fn verify_layout(candidate: &Connection) -> Result<(), UpgradeError> {
    let version = candidate.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?;
    if version != TARGET_VERSION {
        return Err(UpgradeError::Version(version));
    }
    verify_catalog(&objects(candidate)?)
}

pub(super) fn verify_catalog(source: &Objects) -> Result<(), UpgradeError> {
    let (target, without_order, with_altered_order) = reference_catalogs()?;
    validate_catalog(
        source,
        &target,
        &without_order,
        &with_altered_order,
        false,
        TARGET_VERSION,
    )
}

fn reference_catalogs() -> rusqlite::Result<(Objects, Objects, Objects)> {
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(SCHEMA)?;
    let original_branches =
        include_str!("v27/turn_branch_storage.sql").replace(&format!("    {ORDER_COLUMN},\n"), "");
    let historical = Connection::open_in_memory()?;
    historical.execute_batch(&original_branches)?;
    let without_order = objects(&historical)?;
    historical.execute_batch(ADD_ORDER)?;
    Ok((objects(&expected)?, without_order, objects(&historical)?))
}

fn validate_catalog(
    source: &Objects,
    target: &Objects,
    old_branches: &Objects,
    altered_branches: &Objects,
    has_allowlist: bool,
    version: i64,
) -> Result<(), UpgradeError> {
    for (name, object) in source {
        let (kind, ddl) = object;
        let valid = match name.as_str() {
            "branches" => {
                Some(object) == target.get(name)
                    || (version < TARGET_VERSION && Some(object) == old_branches.get(name))
                    || Some(object) == altered_branches.get(name)
            }
            // The surviving DDL is checked after DROP COLUMN.
            "bot_channel_accounts" if has_allowlist => version < 34 && kind == "table",
            "bot_channel_accounts" => target.get(name).is_some_and(|(expected_kind, expected)| {
                kind == expected_kind
                    && (ddl == expected
                        || expected
                            .strip_suffix("\n)")
                            .is_some_and(|body| ddl.strip_suffix(')') == Some(body)))
            }),
            "bot_auto_accounts" => {
                version < TARGET_VERSION && kind == "table" && ddl == EMPTY_LEGACY_ACCOUNTS
            }
            "bot_account_thread_senders" | "bot_channel_policies" => version < 34 && kind == "view",
            "bot_private_channel_inputs" => {
                if version >= 34 {
                    Some(object) == target.get(name)
                } else {
                    kind == "view"
                }
            }
            "channel_credentials_prune" => version < TARGET_VERSION && kind == "trigger",
            "bot_qq_chat_scope" => version < 34 && kind == "table",
            // Fresh DDL and old startup DDL differ in formatting only.
            "channel_credentials" => target.get(name).is_some_and(|(expected_kind, expected)| {
                kind == expected_kind
                    && ddl
                        .replace("channel_credentials (", "channel_credentials(")
                        .split_whitespace()
                        .eq(expected.split_whitespace())
            }),
            _ => Some(object) == target.get(name),
        };
        if !valid {
            return Err(UpgradeError::Schema);
        }
    }
    for name in target.keys().filter(|name| !source.contains_key(*name)) {
        if version == TARGET_VERSION {
            return Err(UpgradeError::Schema);
        }
        let optional = match name.as_str() {
            "turns_session_order" | "turns_branch_state" => true,
            "bot_threads" => version == 28,
            "bot_threads_by_owner" | "bot_account_threads_route" => true,
            "bot_channel_accounts" | "bot_account_threads" | "channel_credentials" => version <= 29,
            "bot_private_channel_inputs" => version < 34,
            _ => false,
        };
        if !optional {
            return Err(UpgradeError::Schema);
        }
    }
    Ok(())
}

pub(super) fn objects(conn: &Connection) -> rusqlite::Result<Objects> {
    let mut statement = conn.prepare(
        "SELECT name,type,sql FROM main.sqlite_schema WHERE sql IS NOT NULL AND name NOT GLOB 'sqlite_*'",
    )?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?;
    rows.collect()
}

fn validate_qq_scope_table(conn: &Connection) -> Result<(), UpgradeError> {
    let mut statement = conn
        .prepare("SELECT name,hidden FROM pragma_table_xinfo('bot_qq_chat_scope') ORDER BY cid")?;
    let columns = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i32>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !matches!(columns.as_slice(), [(account, 0), (scope, 0)]
        if account == "account_id" && matches!(scope.as_str(), "scope" | "chat_scope"))
    {
        return Err(UpgradeError::Schema);
    }
    Ok(())
}

fn has_channel_allowlists(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM channels WHERE json_type(config,'$.allowed_senders') IS NOT NULL)",
        [],
        |row| row.get(0),
    )
}

fn validate_integrity(conn: &Connection) -> Result<(), UpgradeError> {
    let integrity: String = conn.query_row("PRAGMA main.integrity_check", [], |row| row.get(0))?;
    if integrity != "ok" || conn.prepare("PRAGMA main.foreign_key_check")?.exists([])? {
        return Err(UpgradeError::Integrity);
    }
    Ok(())
}

// Prove the same chain as runtime refresh_in: the first execution starts
// at fork; every subsequent execution starts at the preceding end; the head
// ends within the last owned execution (or at fork if there are none).
const REBUILD_ORDER: &str = "
    WITH execution AS (
        SELECT rowid, session_id, branch_id, id, parent_kind, parent_turn_id, parent_item_id,
               lag(id) OVER (PARTITION BY session_id, branch_id ORDER BY rowid) AS previous_id
        FROM turns WHERE state_kind IN ('running','finished')
    ), chain AS (
        SELECT e.session_id, e.branch_id, max(e.rowid) AS last_rowid,
               min(CASE WHEN e.id IS NULL THEN 0
                        WHEN e.previous_id IS NULL THEN
                            e.parent_kind IS json_extract(b.fork,'$.kind')
                            AND e.parent_turn_id IS b.fork_turn_id AND e.parent_item_id IS b.fork_item_id
                        ELSE e.parent_kind IS 'end_of_turn'
                            AND e.parent_turn_id IS e.previous_id AND e.parent_item_id IS NULL END) AS intact
        FROM execution e JOIN branches b ON b.session_id=e.session_id AND b.id=e.branch_id
        GROUP BY e.session_id,e.branch_id
    )
    UPDATE branches AS b SET rowid_ordered=coalesce(
        (SELECT c.intact AND b.head_turn_id IS t.id
         FROM chain c JOIN turns t ON t.rowid=c.last_rowid
         WHERE c.session_id=b.session_id AND c.branch_id=b.id),
        b.head_turn_id IS b.fork_turn_id AND b.head_item_id IS b.fork_item_id
    );";

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(version: i64) -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(BASE).unwrap();
        c.execute_batch(THREADS).unwrap();
        // Schema 28 also exists as the unstarted 27→28 result, without credentials.
        if version >= 29 {
            c.execute_batch(CREDENTIALS).unwrap();
        }
        c.pragma_update(None, "user_version", version).unwrap();
        c
    }

    const OWNER: &str = "11111111-1111-4111-8111-111111111111";

    fn add_owner(c: &Connection, sql: &str) {
        c.execute_batch(&format!(
            r#"BEGIN;
             INSERT INTO projects (id,directory) VALUES('project','/fixture');
             INSERT INTO sessions (id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at)
                 VALUES('owner','project','owner','branch','edited name','{{}}','now','now');
             INSERT INTO branches (id,session_id,request,next_queue) VALUES('branch','owner','{{}}',1);
             INSERT INTO bots (session_id,enabled,creation_spec) VALUES('owner',1,'{{"id":"{OWNER}","config":{{"name":"original name","model":null,"profile":{{"description":"fixture","instructions":"fixture","tools":[],"skills":[],"mcp_servers":[]}},"allowed_projects":[],"enabled":false}}}}');
             {sql}
             COMMIT;"#
        ).replace("'owner'", &format!("'{OWNER}'")))
        .unwrap();
    }

    #[test]
    fn upgrades_each_supported_label() {
        for version in 28..TARGET_VERSION {
            let mut c = fixture(version);
            upgrade(&mut c).unwrap();
            assert_eq!(
                c.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                    .unwrap(),
                TARGET_VERSION,
                "source version {version}"
            );
        }
    }

    #[test]
    fn upgrades_schema34_with_retired_account_table_and_altered_account_ddl() {
        let mut c = fixture(34);
        let accounts = objects(&c)
            .unwrap()
            .remove("bot_channel_accounts")
            .unwrap()
            .1;
        let ddl = format!(
            "DROP TABLE bot_channel_accounts; {}); {EMPTY_LEGACY_ACCOUNTS};",
            accounts.strip_suffix("\n)").unwrap()
        );
        c.execute_batch(&ddl).unwrap();
        add_owner(
            &c,
            r#"INSERT INTO bot_channel_accounts VALUES('qq:test','owner','{"kind":"qq","app_id":"test"}');"#,
        );
        upgrade(&mut c).unwrap();
        verify_current(&c).unwrap();
        assert!(!objects(&c).unwrap().contains_key("bot_auto_accounts"));
        assert_eq!(
            c.query_row("SELECT account_id FROM bot_channel_accounts", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
            "qq:test"
        );
    }

    #[test]
    fn adds_missing_tables_and_rebuilds_order_without_recovering_running_turns() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(&BASE.replace(&format!("    {ORDER_COLUMN},\n"), ""))
            .unwrap();
        c.execute_batch(
            "PRAGMA user_version=28;
             DROP INDEX turns_session_order;
             DROP INDEX turns_branch_state;",
        )
        .unwrap();
        add_owner(
            &c,
            r#"
            INSERT INTO branches (id,session_id,request,next_queue) VALUES('other','owner','{}',1);
            INSERT INTO turns (rowid,id,session_id,branch_id,created_at,state) VALUES
                (4,'ancestor','owner','branch','now','{"kind":"finished","execution":"conversation","parent":null,"started_at":"now","finished_at":"now","result":{"kind":"yielded"},"usage":{"input_tokens":0,"output_tokens":0,"generation_ms":0}}'),
                (7,'active','owner','branch','now','{"kind":"running","execution":"conversation","parent":{"kind":"end_of_turn","turn_id":"ancestor"},"started_at":"now","usage":{"input_tokens":0,"output_tokens":0,"generation_ms":0}}'),
                (8,'side','owner','other','now','{"kind":"finished","execution":"conversation","parent":{"kind":"end_of_turn","turn_id":"ancestor"},"started_at":"now","finished_at":"now","result":{"kind":"yielded"},"usage":{"input_tokens":0,"output_tokens":0,"generation_ms":0}}');
            UPDATE branches SET head='{"kind":"running","turn_id":"active"}' WHERE id='branch';
            UPDATE branches SET head='{"kind":"fixed","cursor":{"kind":"end_of_turn","turn_id":"side"}}' WHERE id='other';
            "#,
        );
        upgrade(&mut c).unwrap();
        let actual = c
            .query_row(
                "SELECT b.rowid_ordered, o.rowid_ordered, t.rowid, t.state_kind
                 FROM branches b, branches o, turns t
                 WHERE b.id='branch' AND o.id='other' AND t.id='active'",
                [],
                |r| {
                    Ok((
                        r.get::<_, i32>(0)?,
                        r.get::<_, i32>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(actual, (1, 0, 7, "running".into()));
        verify_current(&c).unwrap();
        let ddl = objects(&c).unwrap();
        for name in [
            "bot_private_channel_inputs",
            "channel_credentials",
            "turns_branch_state",
            "turns_session_order",
        ] {
            assert!(ddl.contains_key(name), "missing {name}");
        }
    }

    #[test]
    fn retires_sender_and_qq_policies_without_mutating_account_or_history_facts() {
        let mut c = fixture(33);
        c.execute_batch(
            "DROP VIEW bot_private_channel_inputs;
             ALTER TABLE bot_channel_accounts ADD COLUMN allowed_senders TEXT NOT NULL DEFAULT '[]';
             CREATE VIEW bot_account_thread_senders AS SELECT allowed_senders FROM bot_channel_accounts;
             CREATE TABLE bot_qq_chat_scope(account_id TEXT PRIMARY KEY, scope TEXT NOT NULL);
             CREATE VIEW bot_channel_policies AS SELECT scope FROM bot_qq_chat_scope;
             CREATE TRIGGER channel_credentials_prune AFTER DELETE ON channels BEGIN
                 DELETE FROM channel_credentials;
             END;",
        )
        .unwrap();
        add_owner(
            &c,
            r#"
            INSERT INTO bot_channel_accounts VALUES('qq:test','owner','{"kind":"qq","app_id":"test","app_secret_env":""}','["old-sender"]');
            INSERT INTO bot_qq_chat_scope VALUES('qq:test','group');
            INSERT INTO channel_credentials VALUES('qq:test','fixture-value','fixture-version');
            INSERT INTO channel_cursors VALUES('qq:test','cursor');
            INSERT INTO channels VALUES('historical','owner','{"id":"historical","allowed_senders":["old-sender"],"conversation":"group:old","transport":{"kind":"qq","app_id":"test","app_secret_env":"OLD_ENV_NAME"}}',1);
            INSERT INTO turns (id,session_id,branch_id,created_at,state) VALUES
                ('pending','owner','branch','now','{"kind":"pending","first_item":"message"}');
            INSERT INTO items (id,session_id,turn_id,position,body) VALUES
                ('message','owner','pending',0,'{"kind":"message"}');
            INSERT INTO channel_inputs VALUES('message','historical','external','old-sender','group:old','reply');
            INSERT INTO channel_deliveries VALUES('delivery','historical','message','external','group:old','reply',1,'preserved','sending',1,NULL,NULL,'now','now');
            "#,
        );
        upgrade(&mut c).unwrap();
        let facts: (String, String, String, String, String, String) = c
            .query_row(
                "SELECT bot_id,secret,version,cursor,config,state FROM bot_channel_accounts
                 JOIN channel_credentials USING(account_id) JOIN channel_cursors USING(account_id)
                 JOIN channels USING(bot_id) JOIN channel_deliveries ON channel_id=channels.id",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            facts,
            (
                OWNER.into(),
                "fixture-value".into(),
                "fixture-version".into(),
                "cursor".into(),
                r#"{"id":"historical","conversation":"group:old","transport":{"kind":"qq","app_id":"test"}}"#.into(),
                "sending".into(),
            )
        );
        verify_current(&c).unwrap();
        assert_eq!(
            c.query_row("SELECT transport FROM bot_channel_accounts", [], |r| r
                .get::<_, String>(
                0
            ))
            .unwrap(),
            r#"{"kind":"qq","app_id":"test"}"#
        );
        let ddl = objects(&c).unwrap();
        for name in [
            "bot_account_thread_senders",
            "bot_qq_chat_scope",
            "bot_channel_policies",
            "channel_credentials_prune",
        ] {
            assert!(!ddl.contains_key(name), "leftover {name}");
        }
        assert!(!ddl["bot_channel_accounts"].1.contains("allowed_senders"));
    }

    #[test]
    fn rolls_back_when_a_retired_table_hides_unknown_columns() {
        let mut c = fixture(32);
        c.execute_batch(
            "CREATE TABLE bot_qq_chat_scope(account_id TEXT PRIMARY KEY, scope TEXT, extra TEXT);
             INSERT INTO bot_qq_chat_scope VALUES('account','group','keep');
             CREATE VIEW bot_channel_policies AS SELECT scope FROM bot_qq_chat_scope;",
        )
        .unwrap();
        let before = objects(&c).unwrap();
        assert!(matches!(upgrade(&mut c), Err(UpgradeError::Schema)));
        assert_eq!(objects(&c).unwrap(), before);
        let preserved = c
            .query_row("SELECT extra FROM bot_qq_chat_scope", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap();
        assert_eq!(preserved, "keep");
        let version = c
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap();
        assert_eq!(version, 32);
    }

    #[test]
    fn upgraded_bare_candidate_matches_the_fresh_runtime_schema() {
        let fresh = Connection::open_in_memory().unwrap();
        fresh.execute_batch(SCHEMA).unwrap();
        let mut converted = fixture(28);
        upgrade(&mut converted).unwrap();
        assert_eq!(objects(&converted).unwrap(), objects(&fresh).unwrap());
    }

    #[test]
    fn rejects_sender_policy_on_an_already_policy_free_label() {
        let mut c = fixture(34);
        add_owner(
            &c,
            r#"INSERT INTO channels VALUES('historical','owner','{"allowed_senders":["old-sender"]}',1);"#,
        );
        assert!(matches!(upgrade(&mut c), Err(UpgradeError::Schema)));
    }

    #[test]
    fn rejects_a_spoofed_current_database() {
        let c = fixture(TARGET_VERSION);
        c.execute_batch("DROP INDEX turns_branch_state;").unwrap();
        assert!(matches!(verify_current(&c), Err(UpgradeError::Schema)));
    }

    #[test]
    fn rolls_back_when_the_root_creation_spec_is_unknown() {
        let mut c = fixture(28);
        add_owner(&c, "UPDATE bots SET creation_spec='{}';");
        assert!(matches!(
            upgrade(&mut c),
            Err(UpgradeError::BotCreationSpec)
        ));
        assert!(!objects(&c).unwrap().contains_key("channel_credentials"));
        assert_eq!(
            c.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            28
        );
    }

    #[test]
    fn rejects_a_missing_runtime_table_or_foreign_key_violation() {
        let mut c = fixture(34);
        c.execute_batch("DROP TABLE goals;").unwrap();
        assert!(matches!(upgrade(&mut c), Err(UpgradeError::Schema)));

        let mut c = fixture(34);
        c.pragma_update(None, "foreign_keys", false).unwrap();
        c.execute_batch("INSERT INTO bot_channel_accounts VALUES('qq:test','missing','{}');")
            .unwrap();
        assert!(matches!(upgrade(&mut c), Err(UpgradeError::Integrity)));
    }
}
