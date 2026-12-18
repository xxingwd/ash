//! Isolated, schema-checked storage for the flat development host.
use super::{configure_writer, db, Connection, Result, Store};
use ash_core::AshError;
use ash_migrate::{
    initialize_flat_preview, verify_flat_preview, LockedDirectory, FLAT_PREVIEW_DATABASE,
};
use rusqlite::OpenFlags;
use std::{
    fs::{DirBuilder, OpenOptions},
    path::{Path, PathBuf},
};

impl Store {
    pub(crate) async fn open_flat_preview(path: PathBuf, resume: bool) -> Result<Self> {
        Self::open_flat_directory(path, resume, true).await
    }

    pub(crate) async fn open_flat_configured(path: PathBuf, resume: bool) -> Result<Self> {
        Self::open_flat_directory(path, resume, false).await
    }

    async fn open_flat_directory(
        path: PathBuf,
        resume: bool,
        create_directory: bool,
    ) -> Result<Self> {
        if !path.is_absolute() {
            return Err(AshError::Config(
                "Flat preview data directory must be absolute".into(),
            ));
        }
        Self::open_worker(Some(path.clone()), move || {
            open_database(&path, resume, create_directory)
        })
        .await
    }
}

pub(super) fn open_reader(lock: &LockedDirectory) -> Result<Connection> {
    Connection::open_with_flags(
        lock.path().join(FLAT_PREVIEW_DATABASE),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(db)
}

fn open_database(
    path: &Path,
    resume: bool,
    create_directory: bool,
) -> Result<(Connection, LockedDirectory)> {
    if resume || !create_directory {
        path.metadata().map_err(AshError::Io)?;
    } else {
        let mut dir = DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dir.mode(0o700);
        }
        dir.create(path).map_err(AshError::Io)?;
    }
    let lock = LockedDirectory::acquire(path).map_err(db)?;
    let database = lock.path().join(FLAT_PREVIEW_DATABASE);
    if resume {
        let probe = open_reader(&lock)?;
        verify_flat_preview(&probe).map_err(|error| {
            AshError::Config(
                format!("Incompatible flat preview database: {error}; see MIGRATING.md").into(),
            )
        })?;
    } else {
        let mut file = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            file.mode(0o600);
        }
        file.write(true)
            .create_new(true)
            .open(&database)
            .map_err(AshError::Io)?;
    }
    let mut connection = Connection::open_with_flags(
        &database,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(db)?;
    configure_writer(&connection)?;
    if !resume {
        let tx = connection.transaction().map_err(db)?;
        initialize_flat_preview(&tx).map_err(db)?;
        tx.commit().map_err(db)?;
    }
    Ok((connection, lock))
}
