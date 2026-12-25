//! Only retire completed command logs in the host's private log directory.
use super::{AgentTerminalSessions, TerminalId};
use rustix::{
    fs::{open, openat, unlinkat, AtFlags, Dir, Mode, OFlags},
    io::Errno,
};
use std::{
    fs::File,
    io,
    path::Path,
    time::{Duration, Instant, SystemTime},
};

const INTERVAL: Duration = Duration::from_secs(3600);
const MAX_AGE: Duration = Duration::from_secs(7 * 86400);
const MAX_BYTES: u64 = 1024 * 1024 * 1024;
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

impl AgentTerminalSessions {
    pub(super) async fn maintain_logs(&self, root: &Path) {
        {
            let mut last = self.last_sweep.lock();
            if last.is_some_and(|at| at.elapsed() < INTERVAL) {
                return;
            }
            *last = Some(Instant::now());
        }
        let sessions = self.clone();
        let root = root.to_owned();
        let result = tokio::task::spawn_blocking(move || {
            sessions.sweep(&root, SystemTime::now(), MAX_BYTES)
        })
        .await
        .map_err(io::Error::other)
        .and_then(std::convert::identity);
        if let Err(error) = result {
            tracing::warn!(%error, "could not complete command log cleanup");
        }
    }

    fn sweep(&self, root: &Path, now: SystemTime, budget: u64) -> io::Result<()> {
        let base = match open(root, DIRECTORY, Mode::empty()) {
            Err(Errno::NOENT) => return Ok(()),
            other => other?,
        };
        let mut completed = Vec::new();
        let mut total = 0u64;
        for entry in Dir::read_from(&base)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            let Ok(id) = name.parse::<TerminalId>() else {
                continue;
            };
            if name != id.to_string() || self.entries.lock().contains_key(&id) {
                continue;
            }
            let dir = match openat(&base, name, DIRECTORY, Mode::empty()) {
                Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => continue,
                other => other?,
            };
            let file = match openat(
                &dir,
                c"output.log",
                OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Err(Errno::NOENT) => continue,
                other => File::from(other?),
            };
            let meta = file.metadata()?;
            if !meta.is_file() {
                continue;
            }
            total = total.saturating_add(meta.len());
            completed.push((meta.modified()?, id, meta.len()));
        }

        completed.sort_unstable();
        for (modified, id, size) in completed {
            if total <= budget && !now.duration_since(modified).is_ok_and(|age| age >= MAX_AGE) {
                break;
            }
            let name = id.to_string();
            let dir = openat(&base, name.as_str(), DIRECTORY, Mode::empty())?;
            unlinkat(&dir, c"output.log", AtFlags::empty())?;
            match unlinkat(&base, name.as_str(), AtFlags::REMOVEDIR) {
                Ok(()) | Err(Errno::NOTEMPTY) => {}
                Err(error) => return Err(error.into()),
            }
            total -= size;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{PartId, SessionId};
    use std::fs;

    #[test]
    fn age_and_quota_cleanup_preserve_registered_commands_links_and_unrelated_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let sessions = AgentTerminalSessions::default();
        let owner = SessionId::new();
        let active = sessions.reserve(owner, owner, root, PartId::new()).unwrap();
        let now = SystemTime::now();
        let create = |id: TerminalId, age: Duration| {
            let dir = root.join(id.to_string());
            fs::create_dir(&dir).unwrap();
            let file = dir.join("output.log");
            fs::write(&file, b"1234").unwrap();
            File::open(&file).unwrap().set_modified(now - age).unwrap();
            file
        };
        let registered = create(active.session.id, MAX_AGE + INTERVAL);
        let expired = create(TerminalId::new(), MAX_AGE + INTERVAL);
        let unrelated = expired.with_file_name("keep");
        fs::write(&unrelated, "keep").unwrap();
        let oldest = create(TerminalId::new(), INTERVAL);
        let fresh = create(TerminalId::new(), Duration::ZERO);
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("output.log");
        fs::write(&target, "preserve").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join(TerminalId::new().to_string()))
            .unwrap();
        sessions.sweep(root, now, 100).unwrap();
        assert!(!expired.exists() && oldest.exists());
        sessions.sweep(root, now, 4).unwrap();
        assert!(!oldest.exists() && fresh.exists());
        assert!(registered.exists() && unrelated.exists() && target.exists());
    }
}
