//! Hold the directory lock through shutdown and verify the schema before any writable open.
use rusqlite::Connection;
use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};

#[path = "migrations/mod.rs"]
pub(crate) mod migrations;

pub const SCHEMA_VERSION: i64 = 61;

#[derive(Debug, thiserror::Error)]
pub(crate) enum DatabaseError {
    #[error("could not access the data directory")]
    Directory,
    #[error("could not safely open the data-directory lock ash.lock")]
    Lock,
    #[error("data directory is in use by another Ash host")]
    InUse,
    #[error("could not open the SQLite database")]
    Database,
    #[error("unsupported database schema {0} (see MIGRATING.md)")]
    UnsupportedVersion(i64),
    #[error("unrecognized unversioned database schema")]
    Unversioned,
    #[error("database layout does not match schema {0} (see MIGRATING.md)")]
    Layout(i64),
    #[error("could not save a database backup before migration")]
    Backup,
    #[error("migration to schema {target} failed: {source}")]
    Migration {
        target: i64,
        source: rusqlite::Error,
    },
    #[error("foreign key violation during database migration")]
    ForeignKeys,
    #[error("could not initialize the database schema")]
    Initialize,
}

pub(crate) fn initialize(c: &Connection) -> rusqlite::Result<()> {
    c.execute_batch(include_str!("schema.sql"))?;
    c.pragma_update(None, "user_version", SCHEMA_VERSION)
}

pub(crate) fn verify_layout(c: &Connection) -> Result<(), DatabaseError> {
    let expected = Connection::open_in_memory().map_err(|_| DatabaseError::Initialize)?;
    initialize(&expected).map_err(|_| DatabaseError::Initialize)?;
    if schema(c)? != schema(&expected)? {
        return Err(DatabaseError::Layout(SCHEMA_VERSION));
    }
    Ok(())
}

type SchemaRow = (String, String, String, Option<String>);

fn schema(c: &Connection) -> Result<Vec<SchemaRow>, DatabaseError> {
    let mut stmt = c
        .prepare("SELECT type,name,tbl_name,sql FROM sqlite_schema ORDER BY type,name")
        .map_err(|_| DatabaseError::Database)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(|_| DatabaseError::Database)?;
    rows.collect::<rusqlite::Result<_>>()
        .map_err(|_| DatabaseError::Database)
}

/// Exclusive Ash data directory access. Keep this guard alive until the Store closes SQLite.
pub(crate) struct LockedDirectory {
    path: PathBuf,
    lock: File,
}

impl LockedDirectory {
    pub(crate) fn acquire(path: &Path) -> Result<Self, DatabaseError> {
        let mut directory = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory
            .recursive(true)
            .create(path)
            .map_err(|_| DatabaseError::Directory)?;
        let path = path.canonicalize().map_err(|_| DatabaseError::Directory)?;
        let lock_path = path.join("ash.lock");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|_| DatabaseError::Lock)?;
        let metadata = fs::symlink_metadata(&lock_path).map_err(|_| DatabaseError::Lock)?;
        if !metadata.is_file() || !same_lock(&lock, &lock_path, &metadata) {
            return Err(DatabaseError::Lock);
        }
        lock.try_lock().map_err(|_| DatabaseError::InUse)?;
        Ok(Self { path, lock })
    }

    /// The canonical root protected by this directory lock.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Open an independent reader for the already initialized database.
    pub(crate) fn open_read_only(&self) -> Result<Connection, DatabaseError> {
        open_source(&self.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    }

    pub(crate) fn open_database(&self) -> Result<Connection, DatabaseError> {
        use rusqlite::OpenFlags;
        let path = self.path.join("ash.sqlite3");
        // Even a rejected writable connection can checkpoint a crashed host's WAL on close.
        // Decide whether to initialize or reuse the database under the directory lock, read-only.
        let plan = match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => inspect(&self.open_read_only()?)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                create_database_file(&path)?;
                OpenPlan::Create
            }
            _ => return Err(DatabaseError::Database),
        };
        let mut connection = open_source(&self.path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        match plan {
            OpenPlan::Current => {}
            OpenPlan::Upgrade(from) => migrations::upgrade(self, &mut connection, from)?,
            OpenPlan::Create => {
                let tx = connection
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                    .map_err(|_| DatabaseError::Database)?;
                initialize(&tx).map_err(|_| DatabaseError::Initialize)?;
                tx.commit().map_err(|_| DatabaseError::Initialize)?;
            }
        }
        protect_database(&path)?;
        Ok(connection)
    }
}

enum OpenPlan {
    Create,
    Current,
    Upgrade(i64),
}

fn version(c: &Connection) -> Result<i64, DatabaseError> {
    c.pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|_| DatabaseError::Database)
}

fn inspect(probe: &Connection) -> Result<OpenPlan, DatabaseError> {
    match version(probe)? {
        0 => {
            let empty: bool = probe
                .query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)",
                    [],
                    |row| row.get(0),
                )
                .map_err(|_| DatabaseError::Database)?;
            if empty {
                Ok(OpenPlan::Create)
            } else {
                Err(DatabaseError::Unversioned)
            }
        }
        SCHEMA_VERSION => {
            verify_layout(probe)?;
            Ok(OpenPlan::Current)
        }
        old @ migrations::BASE..SCHEMA_VERSION => {
            migrations::verify_source(probe, old)?;
            Ok(OpenPlan::Upgrade(old))
        }
        old => Err(DatabaseError::UnsupportedVersion(old)),
    }
}

impl Drop for LockedDirectory {
    fn drop(&mut self) {
        // Closing a descriptor alone does not release flock from an inherited descriptor.
        let _ = self.lock.unlock();
    }
}

#[cfg(unix)]
fn same_lock(lock: &File, _: &Path, metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    lock.metadata()
        .is_ok_and(|file| file.dev() == metadata.dev() && file.ino() == metadata.ino())
}

#[cfg(not(unix))]
fn same_lock(lock: &File, path: &Path, _: &fs::Metadata) -> bool {
    lock.try_clone()
        .and_then(same_file::Handle::from_file)
        .ok()
        .zip(same_file::Handle::from_path(path).ok())
        .is_some_and(|(a, b)| a == b)
}

fn create_database_file(path: &Path) -> Result<(), DatabaseError> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(|_| DatabaseError::Database)?;
    Ok(())
}

#[cfg(unix)]
fn protect_database(path: &Path) -> Result<(), DatabaseError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|_| DatabaseError::Database)?;
    for name in ["ash.sqlite3-wal", "ash.sqlite3-shm", "ash.sqlite3-journal"] {
        match fs::set_permissions(path.with_file_name(name), fs::Permissions::from_mode(0o600)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(DatabaseError::Database),
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn protect_database(_: &Path) -> Result<(), DatabaseError> {
    Ok(())
}

fn open_source(directory: &Path, mode: rusqlite::OpenFlags) -> Result<Connection, DatabaseError> {
    Connection::open_with_flags(
        directory.join("ash.sqlite3"),
        mode | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| DatabaseError::Database)
}
