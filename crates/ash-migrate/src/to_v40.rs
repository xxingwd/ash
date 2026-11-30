//! Remove ACP-only sessions and restore the native schema and configuration format.

use crate::{database, to_v35, to_v36, to_v37, to_v38, to_v39, InspectionError};
use rusqlite::{Connection, TransactionBehavior};

pub(super) const TARGET_VERSION: i64 = 40;

pub(super) fn verify_layout(db: &Connection) -> Result<(), to_v35::UpgradeError> {
    if db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? != TARGET_VERSION {
        return Err(to_v35::UpgradeError::Schema);
    }
    to_v35::verify_catalog(&to_v35::objects(db)?)
}

fn verify_acp_layout(db: &Connection, version: i64) -> Result<(), to_v35::UpgradeError> {
    let (tables, branch_title): (&[(&str, &str)], bool) = match version {
        to_v36::TARGET_VERSION => (&[("acp_sessions", to_v36::ACP_SESSIONS)], false),
        to_v37::TARGET_VERSION => (
            &[
                ("acp_branches", to_v37::ACP_BRANCHES),
                ("acp_fork_points", to_v37::ACP_FORK_POINTS),
            ],
            false,
        ),
        to_v38::TARGET_VERSION | to_v39::TARGET_VERSION => (
            &[
                ("acp_branches", to_v37::ACP_BRANCHES),
                ("acp_fork_points", to_v37::ACP_FORK_POINTS),
                ("acp_branch_options", to_v38::ACP_BRANCH_OPTIONS),
            ],
            version == to_v39::TARGET_VERSION,
        ),
        _ => return Err(to_v35::UpgradeError::Schema),
    };
    if db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? != version {
        return Err(to_v35::UpgradeError::Schema);
    }
    let mut catalog = to_v35::objects(db)?;
    for &(name, ddl) in tables {
        let (kind, mut actual) = catalog.remove(name).ok_or(to_v35::UpgradeError::Schema)?;
        if branch_title && name == "acp_branches" {
            let prefix = actual
                .strip_suffix(", title TEXT)")
                .ok_or(to_v35::UpgradeError::Schema)?;
            actual = format!("{prefix})");
        }
        if kind != "table" || actual != ddl.trim_end().trim_end_matches(';') {
            return Err(to_v35::UpgradeError::Schema);
        }
    }
    to_v35::verify_catalog(&catalog)
}

pub(super) fn upgrade(db: &mut Connection, source_version: i64) -> Result<(), InspectionError> {
    db.pragma_update(None, "foreign_keys", true)
        .map_err(|_| InspectionError::Upgrade)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| InspectionError::Upgrade)?;
    if source_version <= 35 {
        to_v35::verify_current(&tx).map_err(|_| InspectionError::Upgrade)?;
    } else {
        if !(to_v36::TARGET_VERSION..=to_v39::TARGET_VERSION).contains(&source_version) {
            return Err(InspectionError::UnsupportedVersion(source_version));
        }
        verify_acp_layout(&tx, source_version).map_err(|_| InspectionError::Upgrade)?;
        to_v35::verify_facts(&tx).map_err(|_| InspectionError::Upgrade)?;
        // Reject unknown or ambiguous envelopes rather than guessing which sessions are safe.
        let invalid: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE CASE
              WHEN typeof(config) != 'text' OR NOT json_valid(config) THEN 1
              WHEN json_type(config) != 'object' THEN 1
              WHEN (SELECT count(*) FROM json_each(config)) != 2 THEN 1
              WHEN json_extract(config,'$.kind')='native' AND json_type(config,'$.agent')='object' THEN 0
              WHEN json_extract(config,'$.kind')='acp' AND json_type(config,'$.engine_id')='text' THEN 0
              ELSE 1 END)", [], |r| r.get(0)).map_err(|_| InspectionError::Upgrade)?;
        if invalid {
            return Err(InspectionError::Upgrade);
        }
        tx.execute_batch("CREATE TEMP TABLE removed_acp(id TEXT PRIMARY KEY);
            INSERT INTO removed_acp SELECT id FROM sessions WHERE json_extract(config,'$.kind')='acp';")
            .map_err(|_| InspectionError::Upgrade)?;
        // Do not allow a cascade to remove native Bot/channel facts or ACP metadata
        // attached to a native session. Other cross-session FKs fail at commit/check.
        let unsafe_common: bool = tx.query_row("SELECT EXISTS(
            SELECT 1 FROM bots WHERE session_id IN (SELECT id FROM removed_acp)
            UNION ALL SELECT 1 FROM agent_creations WHERE source_session IN (SELECT id FROM removed_acp) AND session_id NOT IN (SELECT id FROM removed_acp)
            UNION ALL SELECT 1 FROM channel_inputs c JOIN items i ON i.id=c.input_id WHERE i.session_id IN (SELECT id FROM removed_acp)
            UNION ALL SELECT 1 FROM bot_tasks c JOIN items i ON i.id=c.task_input_id WHERE i.session_id IN (SELECT id FROM removed_acp)
        )", [], |r| r.get(0)).map_err(|_| InspectionError::Upgrade)?;
        let unsafe_bindings: bool = if source_version == 36 {
            tx.query_row("SELECT EXISTS(SELECT 1 FROM acp_sessions WHERE session_id NOT IN (SELECT id FROM removed_acp))", [], |r| r.get(0))
        } else {
            tx.query_row("SELECT EXISTS(
                SELECT 1 FROM acp_branches a JOIN branches b ON b.id=a.branch_id WHERE b.session_id NOT IN (SELECT id FROM removed_acp)
                UNION ALL SELECT 1 FROM acp_fork_points a JOIN turns t ON t.id=a.turn_id WHERE t.session_id NOT IN (SELECT id FROM removed_acp)
            )", [], |r| r.get(0))
        }.map_err(|_| InspectionError::Upgrade)?;
        if unsafe_common || unsafe_bindings {
            return Err(InspectionError::Upgrade);
        }
        tx.execute_batch(
            "DELETE FROM agent_creations WHERE session_id IN (SELECT id FROM removed_acp);
            DELETE FROM host_operations WHERE owner_session IN (SELECT id FROM removed_acp);
            DELETE FROM goals WHERE session_id IN (SELECT id FROM removed_acp);
            DELETE FROM sessions WHERE id IN (SELECT id FROM removed_acp);
            UPDATE sessions SET config=json_extract(config,'$.agent');",
        )
        .map_err(|_| InspectionError::Upgrade)?;
        if source_version == 36 {
            tx.execute_batch("DROP TABLE acp_sessions;")
                .map_err(|_| InspectionError::Upgrade)?;
        } else {
            if source_version >= 38 {
                tx.execute_batch("DROP TABLE acp_branch_options;")
                    .map_err(|_| InspectionError::Upgrade)?;
            }
            tx.execute_batch("DROP TABLE acp_fork_points; DROP TABLE acp_branches;")
                .map_err(|_| InspectionError::Upgrade)?;
        }
        tx.execute_batch("DROP TABLE removed_acp;")
            .map_err(|_| InspectionError::Upgrade)?;
    }
    tx.pragma_update(None, "user_version", TARGET_VERSION)
        .map_err(|_| InspectionError::Upgrade)?;
    verify_layout(&tx).map_err(|_| InspectionError::Upgrade)?;
    to_v35::verify_facts(&tx).map_err(|_| InspectionError::Upgrade)?;
    database::validate_integrity(&tx)?;
    tx.commit().map_err(|_| InspectionError::Upgrade)
}
