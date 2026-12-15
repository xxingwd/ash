//! Isolated, schema-checked storage for the flat development host.
use super::{db, run_jobs, Connection, Result, Store};
use ash_core::{AppError, AshError};
use ash_migrate::{
    initialize_flat_preview, verify_flat_preview, LockedDirectory, FLAT_PREVIEW_DATABASE,
};
use rusqlite::OpenFlags;
use std::{
    fs::{DirBuilder, OpenOptions},
    path::{Path, PathBuf},
    thread,
};
use tokio::sync::{mpsc, oneshot};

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
        let (sender, receiver) = mpsc::channel(128);
        let (ready, result) = oneshot::channel();
        let worker_path = path.clone();
        thread::Builder::new()
            .name("ash-flat-preview-sqlite".into())
            .spawn(
                move || match open_database(&worker_path, resume, create_directory) {
                    Ok((mut connection, lock)) => {
                        let closed = if ready.send(Ok(())).is_ok() {
                            run_jobs(&mut connection, receiver)
                        } else {
                            None
                        };
                        drop(connection);
                        drop(lock);
                        if let Some(reply) = closed {
                            let _ = reply.send(());
                        }
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                },
            )
            .map_err(AshError::Io)?;
        result.await.map_err(|_| AppError::StorageUnavailable)??;
        Ok(Self::from_worker(sender, super::Database::Preview(path)))
    }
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
    let nofollow = OpenFlags::SQLITE_OPEN_NOFOLLOW;
    if resume {
        let probe =
            Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY | nofollow)
                .map_err(db)?;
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
    let mut connection =
        Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_WRITE | nofollow)
            .map_err(db)?;
    connection
        .execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;")
        .map_err(db)?;
    if !resume {
        let tx = connection.transaction().map_err(db)?;
        initialize_flat_preview(&tx).map_err(db)?;
        tx.commit().map_err(db)?;
    }
    Ok((connection, lock))
}
