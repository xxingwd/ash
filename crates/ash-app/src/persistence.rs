use std::{io, io::Write, path::Path};

use anyhow::{Context, Result};
use ash_core::AppError;

pub(crate) struct Replaced<T> {
    pub value: T,
    pub durability: std::result::Result<(), AppError>,
}

/// Replace an entry in the existing data directory and sync its publication.
pub(crate) fn replace_file<T>(path: &Path, bytes: &[u8], value: T) -> Result<Replaced<T>> {
    replace_with_sync(path, bytes, value, sync_directory)
}

fn replace_with_sync<T>(
    path: &Path,
    bytes: &[u8],
    value: T,
    sync: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<Replaced<T>> {
    let directory = path
        .parent()
        .context("replacement path has no parent directory")?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    // The file is already visible. Callers must install the new live state even if fsync fails.
    let durability = sync(directory).map_err(|error| {
        tracing::error!(path = %path.display(), %error, "configuration replaced but directory sync failed");
        AppError::OutcomeUnknown
    });
    Ok(Replaced { value, durability })
}

#[cfg(unix)]
fn sync_directory(directory: &Path) -> io::Result<()> {
    std::fs::File::open(directory)?.sync_all()
}

#[cfg(not(unix))]
fn sync_directory(_: &Path) -> io::Result<()> {
    // Preserve the platform's atomic replacement semantics without Unix directory fsync.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_directory_sync_does_not_hide_the_published_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config");
        std::fs::write(&path, b"old").unwrap();
        let replacement = replace_with_sync(&path, b"new", "new", |parent| {
            assert_eq!(parent, dir.path());
            assert_eq!(std::fs::read(&path).unwrap(), b"new");
            Err(io::Error::other("injected sync failure"))
        })
        .unwrap();
        assert_eq!(replacement.value, "new");
        assert_eq!(replacement.durability, Err(AppError::OutcomeUnknown));
    }
}
