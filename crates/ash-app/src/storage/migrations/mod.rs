//! Reconstruct historical layouts in memory so an untrusted version number
//! alone can never authorize an upgrade.
use super::{schema, verify_layout, DatabaseError, LockedDirectory, SCHEMA_VERSION};
use rusqlite::{Connection, TransactionBehavior};

pub(crate) const BASE: i64 = 54;
const BASE_SCHEMA: &str = include_str!("054.sql");
const STEPS: [&str; (SCHEMA_VERSION - BASE) as usize] = [
    include_str!("055.sql"),
    include_str!("056.sql"),
    include_str!("057.sql"),
    include_str!("058.sql"),
    include_str!("059.sql"),
    include_str!("060.sql"),
    include_str!("061.sql"),
    include_str!("062.sql"),
];

fn apply(c: &Connection, from: i64, to: i64) -> Result<(), DatabaseError> {
    for target in from + 1..=to {
        let sql = STEPS[(target - BASE - 1) as usize];
        c.execute_batch(sql)
            .and_then(|()| c.pragma_update(None, "user_version", target))
            .map_err(|source| DatabaseError::Migration { target, source })?;
    }
    Ok(())
}

fn historical(version: i64) -> Result<Connection, DatabaseError> {
    let c = Connection::open_in_memory().map_err(|_| DatabaseError::Initialize)?;
    c.execute_batch(BASE_SCHEMA)
        .and_then(|()| c.pragma_update(None, "user_version", BASE))
        .map_err(|_| DatabaseError::Initialize)?;
    apply(&c, BASE, version)?;
    Ok(c)
}

pub(super) fn verify_source(c: &Connection, version: i64) -> Result<(), DatabaseError> {
    if schema(c)? != schema(&historical(version)?)? {
        return Err(DatabaseError::Layout(version));
    }
    Ok(())
}

pub(super) fn upgrade(
    directory: &LockedDirectory,
    c: &mut Connection,
    from: i64,
) -> Result<(), DatabaseError> {
    c.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;")
        .map_err(|_| DatabaseError::Database)?;
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| DatabaseError::Database)?;
    // BEGIN IMMEDIATE pins the last committed snapshot for the backup reader.
    let source = directory.open_read_only()?;
    if super::version(&source)? != from {
        return Err(DatabaseError::Layout(from));
    }
    let backup = tempfile::Builder::new()
        .prefix(&format!("ash.before-v{from}-"))
        .suffix(".tmp")
        .tempfile_in(directory.path())
        .map_err(|_| DatabaseError::Backup)?;
    source
        .backup(rusqlite::MAIN_DB, backup.path(), None)
        .map_err(|_| DatabaseError::Backup)?;
    drop(source);

    apply(&tx, from, SCHEMA_VERSION)?;
    verify_layout(&tx)?;
    let invalid: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check)",
            [],
            |row| row.get(0),
        )
        .map_err(|_| DatabaseError::Database)?;
    if invalid {
        return Err(DatabaseError::ForeignKeys);
    }
    let path = backup.path().with_extension("sqlite3");
    backup
        .persist_noclobber(&path)
        .map_err(|_| DatabaseError::Backup)?;
    tx.commit().map_err(|source| DatabaseError::Migration {
        target: SCHEMA_VERSION,
        source,
    })?;
    tracing::info!(from, to = SCHEMA_VERSION, backup = %path.display(), "upgraded Ash database");
    Ok(())
}

#[cfg(test)]
mod tests;
