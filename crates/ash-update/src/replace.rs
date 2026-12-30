use anyhow::{ensure, Context, Result};
use same_file::Handle;
use std::{fs, path::PathBuf};
use tempfile::{NamedTempFile, TempPath};

pub(super) struct Target {
    path: PathBuf,
    original: Handle,
}

impl Target {
    pub fn open(path: PathBuf) -> Result<Self> {
        let path = path.canonicalize()?;
        let original = Handle::from_file(fs::File::open(&path)?)?;
        Ok(Self { path, original })
    }

    pub fn stage(&self) -> Result<NamedTempFile> {
        let dir = self.path.parent().context("程序路径缺少父目录")?;
        NamedTempFile::new_in(dir)
            .with_context(|| format!("请将程序放在可写目录中，当前目录 {}", dir.display()))
    }

    pub fn replace(&self, staged: TempPath) -> Result<()> {
        // Another running instance may already have updated the same path.
        let lock = fs::File::open(&self.path)?;
        lock.try_lock().context("程序正在更新")?;
        ensure!(
            self.original == Handle::from_path(&self.path)?,
            "程序已被替换，请重新启动"
        );
        #[cfg(not(windows))]
        {
            fs::set_permissions(&staged, self.original.as_file().metadata()?.permissions())?;
            staged.persist(&self.path)?;
        }
        #[cfg(windows)]
        {
            let backup = swap(&self.path, staged)?;
            drop(lock);
            // Only schedule cleanup after the new executable is in place.
            if let Err(error) = self_replace::self_delete_at(&backup) {
                eprintln!("清理旧程序失败: {error}");
            }
        }
        Ok(())
    }
}

// Windows allows renaming a running image, but not overwriting it.
#[cfg(windows)]
fn swap(exe: &std::path::Path, staged: TempPath) -> Result<TempPath> {
    let mut backup =
        NamedTempFile::new_in(staged.parent().context("临时文件缺少父目录")?)?.into_temp_path();
    fs::rename(exe, &backup)?;
    // If even restoration fails, keep the original for manual recovery.
    backup.disable_cleanup(true);
    if let Err(error) = staged.persist_noclobber(exe) {
        let saved = backup.display().to_string();
        backup
            .persist_noclobber(exe)
            .with_context(|| format!("无法还原程序，原文件位于 {saved}"))?;
        return Err(error.into());
    }
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn replaces_running_binary() {
        if let Some(copy) = std::env::var_os("ASH_UPDATE_TEST_CHILD") {
            assert_eq!(
                std::env::current_exe().unwrap().canonicalize().unwrap(),
                PathBuf::from(copy).canonicalize().unwrap()
            );
            let target = Target::open(std::env::current_exe().unwrap()).unwrap();
            let staged = target.stage().unwrap().into_temp_path();
            fs::write(&staged, b"replacement").unwrap();
            target.replace(staged).unwrap();
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("renamed ash.exe");
        fs::copy(std::env::current_exe().unwrap(), &path).unwrap();
        let status = Command::new(&path)
            .args(["--exact", "replace::tests::replaces_running_binary"])
            .env("ASH_UPDATE_TEST_CHILD", &path)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(path.metadata().unwrap().permissions().mode() & 0o111, 0);
        }
    }

    #[cfg(windows)]
    #[test]
    fn restores_original_when_replacement_fails() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("ash.exe");
        fs::write(&exe, "original").unwrap();
        let missing = NamedTempFile::new_in(dir.path()).unwrap().into_temp_path();
        fs::remove_file(&missing).unwrap();
        assert!(swap(&exe, missing).is_err());
        assert_eq!(fs::read(exe).unwrap(), b"original");
    }

    #[test]
    fn does_not_overwrite_a_newer_install() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ash.exe");
        fs::write(&path, "old").unwrap();
        let target = Target::open(path.clone()).unwrap();
        fs::rename(&path, dir.path().join("previous")).unwrap();
        fs::write(&path, "newer").unwrap();
        let staged = target.stage().unwrap().into_temp_path();
        assert!(target.replace(staged).is_err());
        assert_eq!(fs::read(path).unwrap(), b"newer");
    }
}
