//! Owned temporary SQLite files for the offline migration only.
use rusqlite::{Connection, OpenFlags};
use std::{fs, path::Path};
use tempfile::NamedTempFile;

pub(super) struct OwnedTemp(Option<NamedTempFile>);
impl OwnedTemp {
    pub(super) fn new(directory: &Path, prefix: &str) -> std::io::Result<Self> {
        let mut file = tempfile::Builder::new()
            .prefix(prefix)
            .tempfile_in(directory)?;
        // Default NamedTempFile cleanup follows the pathname, which may no longer
        // refer to the file that we created. Drop below checks identity first.
        file.disable_cleanup(true);
        Ok(Self(Some(file)))
    }
    fn file(&self) -> std::io::Result<&NamedTempFile> {
        self.0
            .as_ref()
            .ok_or_else(|| std::io::Error::other("temporary file already published"))
    }
    pub(super) fn verify(&self) -> std::io::Result<()> {
        let file = self.file()?;
        let expected = file.as_file().metadata()?;
        let actual = fs::symlink_metadata(file.path())?;
        if same_file(&expected, &actual) {
            Ok(())
        } else {
            Err(std::io::Error::other("temporary file identity changed"))
        }
    }
    pub(super) fn open(&self, read_only: bool) -> Result<Connection, ()> {
        self.verify().map_err(|_| ())?;
        let flags = if read_only {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        } | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let connection = Connection::open_with_flags(self.file().map_err(|_| ())?.path(), flags)
            .map_err(|_| ())?;
        self.verify().map_err(|_| ())?;
        Ok(connection)
    }
    pub(super) fn sync(&self) -> std::io::Result<()> {
        self.verify()?;
        self.file()?.as_file().sync_all()
    }
    pub(super) fn publish(mut self, destination: &Path, no_clobber: bool) -> std::io::Result<()> {
        self.verify()?;
        let file = self
            .0
            .take()
            .ok_or_else(|| std::io::Error::other("temporary file already published"))?;
        let expected = file.as_file().metadata()?;
        let result = if no_clobber {
            file.persist_noclobber(destination)
        } else {
            file.persist(destination)
        };
        let persisted = match result {
            Ok(file) => file,
            Err(error) => {
                self.0 = Some(error.file);
                return Err(error.error);
            }
        };
        let actual = fs::symlink_metadata(destination)?;
        if !same_file(&expected, &actual) || !same_file(&expected, &persisted.metadata()?) {
            return Err(std::io::Error::other("published file identity changed"));
        }
        Ok(())
    }
    #[cfg(test)]
    fn path(&self) -> std::path::PathBuf {
        self.0.as_ref().unwrap().path().to_owned()
    }
}
impl Drop for OwnedTemp {
    fn drop(&mut self) {
        if self.verify().is_ok() {
            if let Some(file) = &self.0 {
                let _ = fs::remove_file(file.path());
            }
        }
    }
}
#[cfg(unix)]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    b.file_type().is_file() && a.dev() == b.dev() && a.ino() == b.ino()
}
#[cfg(not(unix))]
fn same_file(_: &fs::Metadata, _: &fs::Metadata) -> bool {
    false
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    #[test]
    fn replaced_temp_symlink_is_never_opened_or_removed() {
        let dir = tempfile::tempdir().unwrap();
        let temp = OwnedTemp::new(dir.path(), ".backup-").unwrap();
        let path = temp.path();
        let moved = dir.path().join("owned-moved");
        let sentinel = dir.path().join("sentinel");
        fs::write(&sentinel, b"unchanged").unwrap();
        fs::rename(&path, &moved).unwrap();
        symlink(&sentinel, &path).unwrap();
        assert!(temp.open(false).is_err());
        assert!(temp.publish(&dir.path().join("backup"), true).is_err());
        assert_eq!(fs::read(&sentinel).unwrap(), b"unchanged");
        assert!(fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
    }
    #[test]
    fn replaced_regular_temp_cannot_be_published_as_backup_or_target() {
        let dir = tempfile::tempdir().unwrap();
        let temp = OwnedTemp::new(dir.path(), ".target-").unwrap();
        let path = temp.path();
        fs::rename(&path, dir.path().join("owned-moved")).unwrap();
        fs::write(&path, b"different").unwrap();
        assert!(temp.publish(&dir.path().join("source"), false).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"different");
        assert!(!dir.path().join("source").exists());
    }
}
