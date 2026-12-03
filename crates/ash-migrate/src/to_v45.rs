//! Merge the two schema-44 session tombstone ledgers without changing start receipts.
use crate::{database, to_v35, to_v42, to_v44, InspectionError};
use rusqlite::{Connection, TransactionBehavior};

pub(super) const TARGET_VERSION: i64 = 45;
pub(super) const SCHEMA: &str = include_str!("schema_45.sql");

pub(super) fn verify_layout(db: &Connection) -> Result<(), to_v35::UpgradeError> {
    if db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))? != TARGET_VERSION {
        return Err(to_v35::UpgradeError::Schema);
    }
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(SCHEMA)?;
    let expected = to_v35::objects(&expected)?;
    let actual = to_v35::objects(db)?;
    if actual.len() != expected.len()
        || !actual.iter().all(|(name, (kind, ddl))| {
            expected.get(name).is_some_and(|(expected_kind, expected)| {
                kind == expected_kind && equivalent_ddl(name, ddl, expected)
            })
        })
    {
        return Err(to_v35::UpgradeError::Schema);
    }
    Ok(())
}

pub(super) fn equivalent_ddl(name: &str, actual: &str, expected: &str) -> bool {
    if actual == expected {
        return true;
    }
    // These are the layouts produced by supported older upgrade paths.
    match name {
        "branches" => {
            const ORDER: &str =
                "rowid_ordered INTEGER NOT NULL DEFAULT 0 CHECK(rowid_ordered IN (0,1))";
            const BEFORE_CONSTRAINTS: &str = ",\n    UNIQUE(id,session_id),";
            let altered = expected.replace(&format!("    {ORDER},\n"), "").replace(
                BEFORE_CONSTRAINTS,
                &format!(", {ORDER}{BEFORE_CONSTRAINTS}"),
            );
            actual == altered
        }
        "bot_channel_accounts" => expected
            .strip_suffix("\n)")
            .is_some_and(|body| actual.strip_suffix(')') == Some(body)),
        "channel_credentials" => actual
            .replace("channel_credentials (", "channel_credentials(")
            .split_whitespace()
            .eq(expected.split_whitespace()),
        _ => false,
    }
}

pub(super) fn upgrade(db: &mut Connection) -> Result<(), InspectionError> {
    to_v44::verify_layout(db).map_err(|_| InspectionError::Upgrade)?;
    to_v42::verify_facts(db).map_err(|_| InspectionError::Upgrade)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| InspectionError::Upgrade)?;
    tx.execute_batch(
        "INSERT INTO session_tombstones(session_id)
           SELECT session_id FROM session_start_tombstones
           EXCEPT SELECT session_id FROM session_tombstones;
         DROP TRIGGER session_starts_tombstone;
         DROP TABLE session_start_tombstones;",
    )
    .map_err(|_| InspectionError::Upgrade)?;
    let live_tombstone = tx
        .prepare("SELECT 1 FROM session_tombstones t JOIN sessions s ON s.id=t.session_id")
        .and_then(|mut statement| statement.exists([]))
        .map_err(|_| InspectionError::Upgrade)?;
    if live_tombstone {
        return Err(InspectionError::Facts);
    }
    tx.pragma_update(None, "user_version", TARGET_VERSION)
        .map_err(|_| InspectionError::Upgrade)?;
    verify_layout(&tx).map_err(|_| InspectionError::Upgrade)?;
    database::validate_integrity(&tx)?;
    tx.commit().map_err(|_| InspectionError::Upgrade)
}

#[cfg(test)]
mod tests;
