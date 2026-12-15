//! Stopped-directory lock, snapshot, backup, and verified file replacement.
use crate::migration_files;
use rusqlite::Connection;
use std::{
    fmt,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};

/// Public failures deliberately contain no database payloads or provider/configuration data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectionError {
    Directory,
    Lock,
    InUse,
    Database,
    Schema,
    UnsupportedVersion(i64),
    Unversioned,
    CurrentSchema,
    PreviewOnly,
    Upgrade,
    RollbackSchema,
    RollbackDispatch,
    Facts,
    Conversion,
    Candidate(&'static str),
    CandidateOutput,
    TargetStorage,
    Backup,
    Apply,
}
impl fmt::Display for InspectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Directory => "data directory must already exist and be accessible",
            Self::Lock => "could not safely open the data-directory lock ash.lock",
            Self::InUse => "data directory is in use by another Ash host or migration",
            Self::Database => "could not read the existing SQLite database",
            Self::Schema => "expected the supported schema27 structure; no migration was applied",
            Self::UnsupportedVersion(version) => return write!(f, "unsupported database schema {version}; see MIGRATING.md; use a new data directory"),
            Self::Unversioned => "unrecognized unversioned database schema; see MIGRATING.md",
            Self::PreviewOnly => "this directory contains a flat preview, not an Item ash.sqlite3; use a separate data directory",
            Self::CurrentSchema => "database layout does not match the current schema; see MIGRATING.md",
            Self::Upgrade => "could not upgrade to the current schema; source database not replaced",
            Self::RollbackSchema => "could not convert the schema 45 layout to schema 43",
            Self::RollbackDispatch => "schema 43 cannot preserve paused, queued, or resumable session dispatch state",
            Self::Facts => "database facts or references failed inspection",
            Self::Candidate(stage) => return write!(f,"Item candidate could not preserve {stage}; source database not replaced"),
            Self::CandidateOutput => "candidate and backup must be distinct new files outside the source directory, without SQLite sidecars",
            Self::Conversion => "Turn/Item conversion could not prove a supported mapping",
            Self::TargetStorage => "target fact storage or roundtrip verification failed",
            Self::Backup => "could not create and validate the requested new backup",
            Self::Apply => "migration could not safely replace the database; inspect the backup and data directory",
        })
    }
}
impl std::error::Error for InspectionError {}

/// Exclusive Ash data directory access. Keep this guard alive until the Store closes SQLite.
pub struct LockedDirectory {
    path: PathBuf,
    lock: File,
}

impl LockedDirectory {
    /// Create the directory if needed and take the same lock used by the migration CLI.
    pub fn acquire(path: &Path) -> Result<Self, InspectionError> {
        fs::create_dir_all(path).map_err(|_| InspectionError::Directory)?;
        Self::lock(path, true)
    }

    pub(crate) fn lock(path: &Path, create: bool) -> Result<Self, InspectionError> {
        let path = path
            .canonicalize()
            .map_err(|_| InspectionError::Directory)?;
        let lock_path = path.join("ash.lock");
        // CLI inspection must never create a different lock for an existing host.
        let lock = OpenOptions::new()
            .read(true)
            .write(create)
            .create(create)
            .truncate(false)
            .open(&lock_path)
            .map_err(|_| InspectionError::Lock)?;
        let metadata = fs::symlink_metadata(&lock_path).map_err(|_| InspectionError::Lock)?;
        if !metadata.is_file() || !same_lock(&lock, &lock_path, &metadata) {
            return Err(InspectionError::Lock);
        }
        lock.try_lock().map_err(|_| InspectionError::InUse)?;
        Ok(Self { path, lock })
    }

    /// The canonical root protected by this directory lock.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Open an independent reader for the already initialized database.
    pub fn open_read_only(&self) -> Result<Connection, InspectionError> {
        open_source(&self.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    }

    /// Open an empty or current database; older versions require offline migration.
    /// No application recovery is performed here.
    pub fn open_database(&self) -> Result<Connection, InspectionError> {
        self.open_current(
            crate::CURRENT_SCHEMA_VERSION,
            crate::initialize_schema,
            crate::verify_startup,
        )
    }

    /// Open or create the native Item database. Preview and Turn databases are not opened for writes.
    pub fn open_item_database(&self) -> Result<Connection, InspectionError> {
        self.open_current(
            crate::ITEM_SCHEMA_VERSION,
            |tx| crate::initialize_item_schema(tx),
            crate::verify_item_schema,
        )
    }

    fn open_current(
        &self,
        supported: i64,
        initialize_schema: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<()>,
        verify: impl Fn(&Connection) -> Result<(), InspectionError>,
    ) -> Result<Connection, InspectionError> {
        use rusqlite::OpenFlags;
        let path = self.path.join("ash.sqlite3");
        // Even a rejected writable connection can checkpoint a crashed host's WAL on close.
        // Decide whether to initialize or reuse the database under the directory lock, read-only.
        let initialize = match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => {
                needs_initialization(&self.open_read_only()?, supported, &verify)?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if supported == crate::ITEM_SCHEMA_VERSION {
                    match fs::symlink_metadata(self.path.join(crate::FLAT_PREVIEW_DATABASE)) {
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Ok(_) => return Err(InspectionError::PreviewOnly),
                        Err(_) => return Err(InspectionError::Database),
                    }
                }
                create_database_file(&path)?;
                true
            }
            _ => return Err(InspectionError::Database),
        };
        let mut connection = open_source(&self.path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        if initialize {
            let tx = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(|_| InspectionError::Database)?;
            initialize_schema(&tx).map_err(|_| InspectionError::TargetStorage)?;
            verify(&tx)?;
            tx.commit().map_err(|_| InspectionError::TargetStorage)?;
        }
        protect_database(&path)?;
        Ok(connection)
    }
}

fn needs_initialization(
    probe: &Connection,
    supported: i64,
    verify: impl FnOnce(&Connection) -> Result<(), InspectionError>,
) -> Result<bool, InspectionError> {
    match version(probe)? {
        0 => {
            let empty: bool = probe
                .query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)",
                    [],
                    |row| row.get(0),
                )
                .map_err(|_| InspectionError::Database)?;
            if empty {
                Ok(true)
            } else {
                Err(InspectionError::Unversioned)
            }
        }
        version if version == supported => {
            verify(probe)?;
            Ok(false)
        }
        old => Err(InspectionError::UnsupportedVersion(old)),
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
    lock.metadata().is_ok_and(|file| same_file(&file, metadata))
}

#[cfg(not(unix))]
fn same_lock(lock: &File, path: &Path, _: &fs::Metadata) -> bool {
    lock.try_clone()
        .and_then(same_file::Handle::from_file)
        .ok()
        .zip(same_file::Handle::from_path(path).ok())
        .is_some_and(|(a, b)| a == b)
}

fn create_database_file(path: &Path) -> Result<(), InspectionError> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(|_| InspectionError::Database)?;
    Ok(())
}

#[cfg(unix)]
fn protect_database(path: &Path) -> Result<(), InspectionError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|_| InspectionError::Database)?;
    for name in ["ash.sqlite3-wal", "ash.sqlite3-shm", "ash.sqlite3-journal"] {
        match fs::set_permissions(path.with_file_name(name), fs::Permissions::from_mode(0o600)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(InspectionError::Database),
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn protect_database(_: &Path) -> Result<(), InspectionError> {
    Ok(())
}

pub(crate) fn inspect<R>(
    directory: &Path,
    inspect: impl FnOnce(&rusqlite::Transaction<'_>) -> std::result::Result<R, InspectionError>,
) -> std::result::Result<R, InspectionError> {
    let guard = LockedDirectory::lock(directory, false)?;
    let connection = open_source(&guard.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let transaction = connection
        .unchecked_transaction()
        .map_err(|_| InspectionError::Database)?;
    let report = inspect(&transaction)?;
    transaction
        .commit()
        .map_err(|_| InspectionError::Database)?;
    drop(guard);
    Ok(report)
}

fn open_source(
    directory: &Path,
    mode: rusqlite::OpenFlags,
) -> std::result::Result<Connection, InspectionError> {
    Connection::open_with_flags(
        directory.join("ash.sqlite3"),
        mode | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| InspectionError::Database)
}

pub(crate) fn version(c: &Connection) -> std::result::Result<i64, InspectionError> {
    c.pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|_| InspectionError::Database)
}

pub(crate) fn validate_integrity(c: &Connection) -> std::result::Result<(), InspectionError> {
    let foreign_keys = c
        .prepare("PRAGMA foreign_key_check")
        .and_then(|mut statement| statement.exists([]))
        .map_err(|_| InspectionError::Database)?;
    let integrity: String = c
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(|_| InspectionError::Database)?;
    if foreign_keys || integrity != "ok" {
        return Err(InspectionError::Facts);
    }
    Ok(())
}

pub(crate) fn apply<R>(
    directory: &Path,
    backup_path: &Path,
    prepare: impl FnOnce(
        &rusqlite::Transaction<'_>,
        &mut Connection,
    ) -> Result<(R, bool), InspectionError>,
) -> Result<R, InspectionError> {
    apply_named(directory, backup_path, "ash.sqlite3", prepare)
}

pub(crate) fn apply_named<R>(
    directory: &Path,
    backup_path: &Path,
    name: &str,
    prepare: impl FnOnce(
        &rusqlite::Transaction<'_>,
        &mut Connection,
    ) -> Result<(R, bool), InspectionError>,
) -> Result<R, InspectionError> {
    use rusqlite::OpenFlags;
    use std::time::Duration;
    let guard = LockedDirectory::lock(directory, false)?;
    let directory = &guard.path;
    let lock_path = directory.join("ash.lock");
    let db_path = directory.join(name);
    // A backup must never occupy a database sidecar name, even when that
    // sidecar does not yet exist and create_new would otherwise succeed.
    let backup_parent = backup_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(|_| InspectionError::Backup)?;
    let backup_name = backup_path.file_name().ok_or(InspectionError::Backup)?;
    let backup_path = backup_parent.join(backup_name);
    if backup_parent == *directory
        && [
            "ash.sqlite3",
            "ash.sqlite3-wal",
            "ash.sqlite3-shm",
            "ash.sqlite3-journal",
            "ash.lock",
            crate::FLAT_PREVIEW_DATABASE,
            "flat-preview.sqlite3-wal",
            "flat-preview.sqlite3-shm",
            "flat-preview.sqlite3-journal",
        ]
        .iter()
        .any(|name| backup_name == *name)
    {
        return Err(InspectionError::Backup);
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = backup_path.as_os_str().to_os_string();
        sidecar.push(suffix);
        match fs::symlink_metadata(sidecar) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(InspectionError::Backup),
        }
    }
    let original = fs::symlink_metadata(&db_path).map_err(|_| InspectionError::Database)?;
    if !original.file_type().is_file() {
        return Err(InspectionError::Database);
    }
    let mut source = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| InspectionError::Database)?;
    let reservation = source
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| InspectionError::Database)?;
    let reader = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| InspectionError::Database)?;
    let transaction = reader
        .unchecked_transaction()
        .map_err(|_| InspectionError::Database)?;
    let target_file = migration_files::OwnedTemp::new(directory, ".ash-migrate-")
        .map_err(|_| InspectionError::Apply)?;
    let mut target = target_file
        .open(false)
        .map_err(|_| InspectionError::TargetStorage)?;
    let (report, changed) = prepare(&transaction, &mut target)?;
    if !changed {
        return Ok(report);
    }
    target.close().map_err(|_| InspectionError::TargetStorage)?;
    target_file.sync().map_err(|_| InspectionError::Apply)?;

    // Build and validate on our own inode, then atomically publish without
    // replacing a pre-existing backup. SQLite never opens the user pathname.
    let backup_file = migration_files::OwnedTemp::new(&backup_parent, ".ash-turn-backup-")
        .map_err(|_| InspectionError::Backup)?;
    let mut destination = backup_file
        .open(false)
        .map_err(|_| InspectionError::Backup)?;
    copy(&transaction, &mut destination).map_err(|_| InspectionError::Backup)?;
    destination.close().map_err(|_| InspectionError::Backup)?;
    let reopened = backup_file
        .open(true)
        .map_err(|_| InspectionError::Backup)?;
    if version(&reopened).map_err(|_| InspectionError::Backup)? != version(&transaction)? {
        return Err(InspectionError::Backup);
    }
    validate_integrity(&reopened).map_err(|_| InspectionError::Backup)?;
    reopened.close().map_err(|_| InspectionError::Backup)?;
    backup_file.sync().map_err(|_| InspectionError::Backup)?;
    backup_file
        .publish(&backup_path, true)
        .map_err(|_| InspectionError::Backup)?;
    fs::File::open(&backup_parent)
        .and_then(|f| f.sync_all())
        .map_err(|_| InspectionError::Backup)?;
    transaction
        .commit()
        .map_err(|_| InspectionError::Database)?;
    reader.close().map_err(|_| InspectionError::Database)?;
    reservation
        .commit()
        .map_err(|_| InspectionError::Database)?;
    source
        .busy_timeout(Duration::from_secs(2))
        .map_err(|_| InspectionError::Database)?;
    let (busy, _, _): (i64, i64, i64) = source
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(|_| InspectionError::Apply)?;
    if busy != 0 {
        return Err(InspectionError::Apply);
    }
    source.close().map_err(|_| InspectionError::Apply)?;
    if !same_file(
        &original,
        &fs::symlink_metadata(&db_path).map_err(|_| InspectionError::Apply)?,
    ) || !same_lock(
        &guard.lock,
        &lock_path,
        &fs::symlink_metadata(&lock_path).map_err(|_| InspectionError::Lock)?,
    ) {
        return Err(InspectionError::Apply);
    }
    // After a successful checkpoint and close, any remaining WAL must be empty.
    for suffix in ["-wal", "-shm"] {
        let sidecar = directory.join(format!("{name}{suffix}"));
        match fs::symlink_metadata(&sidecar) {
            Ok(meta) => {
                if !meta.file_type().is_file() || (suffix == "-wal" && meta.len() != 0) {
                    return Err(InspectionError::Apply);
                }
                fs::remove_file(sidecar).map_err(|_| InspectionError::Apply)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(InspectionError::Apply),
        }
    }
    fs::File::open(directory)
        .and_then(|f| f.sync_all())
        .map_err(|_| InspectionError::Apply)?;
    target_file
        .publish(&db_path, false)
        .map_err(|_| InspectionError::Apply)?;
    fs::File::open(directory)
        .and_then(|f| f.sync_all())
        .map_err(|_| InspectionError::Apply)?;
    Ok(report)
}

pub(crate) fn copy(source: &Connection, target: &mut Connection) -> Result<(), rusqlite::Error> {
    let backup = rusqlite::backup::Backup::new(source, target)?;
    loop {
        match backup.step(128)? {
            rusqlite::backup::StepResult::Done => return Ok(()),
            rusqlite::backup::StepResult::More => continue,
            _ => {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                    None,
                ))
            }
        }
    }
}

#[cfg(unix)]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    b.file_type().is_file() && a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_file(_: &std::fs::Metadata, _: &std::fs::Metadata) -> bool {
    // A file-identity proof is required for atomic replacement.
    false
}
