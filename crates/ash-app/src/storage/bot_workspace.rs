//! Provision the dedicated Bot directory under the locked host root.
use ash_core::SessionId;
use std::io;
use std::path::{Path, PathBuf};

pub(super) struct WorkspacePath {
    pub directory: PathBuf,
    root: Option<PathBuf>,
    bot: String,
}

impl WorkspacePath {
    pub(super) fn new(root: Option<PathBuf>, bot: SessionId) -> Self {
        let bot = bot.to_string();
        let directory = root
            .as_deref()
            .unwrap_or_else(|| Path::new(""))
            .join("bots")
            .join(&bot)
            .join("workspace");
        Self {
            directory,
            root,
            bot,
        }
    }

    pub(super) fn provision(&self) -> io::Result<()> {
        if let Some(root) = &self.root {
            provision(root, &self.bot)?;
        }
        Ok(())
    }
}

#[cfg(unix)]
fn provision(root: &Path, bot: &str) -> io::Result<()> {
    use rustix::fs::{mkdirat, open, openat, Mode, OFlags};
    use rustix::io::Errno;

    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut parent = open(root, flags, Mode::empty())?;
    for part in ["bots", bot, "workspace"] {
        match mkdirat(&parent, part, Mode::RWXU) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
        parent = openat(&parent, part, flags, Mode::empty())?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn provision(root: &Path, bot: &str) -> io::Result<()> {
    let mut directory = root.to_path_buf();
    for part in ["bots", bot, "workspace"] {
        directory.push(part);
        match std::fs::create_dir(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        if !std::fs::symlink_metadata(&directory)?.is_dir()
            || directory.canonicalize()? != directory
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Bot workspace cannot redirect to another directory",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_workspace_provision_is_idempotent_inside_the_supplied_root() {
        let root = tempfile::tempdir().unwrap();
        let bot = SessionId::new();
        let path = WorkspacePath::new(Some(root.path().canonicalize().unwrap()), bot);
        path.provision().unwrap();
        path.provision().unwrap();
        assert!(path.directory.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn bot_workspace_rejects_redirect_without_creating_child_in_target() {
        let root = tempfile::tempdir().unwrap();
        let canonical_root = root.path().canonicalize().unwrap();
        let target = canonical_root.join("not-bots");
        std::fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, canonical_root.join("bots")).unwrap();
        let bot = SessionId::new();
        let path = WorkspacePath::new(Some(canonical_root), bot);
        assert!(path.provision().is_err());
        assert!(!target.join(bot.to_string()).exists());
    }
}
