use crate::state::Tree;
use ash_core::{SessionId, ToolError};
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;

pub(crate) fn directory(base: &Path, root: SessionId) -> PathBuf {
    base.join("collab").join(root.to_string())
}
pub(crate) async fn save(base: &Path, root: SessionId, tree: &mut Tree) -> Result<(), ToolError> {
    match publish(base, root, tree).await {
        Ok(()) => Ok(()),
        Err(SaveError::Unpublished(error)) => Err(error),
        Err(SaveError::Published(error)) => {
            // Rename committed the transition. Finish already accepted work,
            // retain its result, and require restore before accepting more.
            if tree.lifecycle == crate::state::Lifecycle::Open {
                tree.lifecycle = crate::state::Lifecycle::Unavailable;
            }
            tracing::error!(%root, %error, "collaboration state published; directory durability uncertain, new submissions paused");
            Ok(())
        }
    }
}

#[derive(Debug)]
pub(crate) enum SaveError {
    Unpublished(ToolError),
    Published(ToolError),
}

impl From<ToolError> for SaveError {
    fn from(error: ToolError) -> Self {
        Self::Unpublished(error)
    }
}

impl From<SaveError> for ToolError {
    fn from(failure: SaveError) -> Self {
        match failure {
            SaveError::Unpublished(error) => error,
            SaveError::Published(error) => self::error(format!(
                "State was published but directory durability is uncertain: {error}"
            )),
        }
    }
}

pub(crate) async fn publish(base: &Path, root: SessionId, tree: &Tree) -> Result<(), SaveError> {
    let directory = directory(base, root);
    tokio::fs::create_dir_all(&directory).await.map_err(error)?;
    let data = serde_json::to_vec(tree).map_err(error)?;
    let temporary = directory.join("state.tmp");
    let mut file = tokio::fs::File::create(&temporary).await.map_err(error)?;
    file.write_all(&data).await.map_err(error)?;
    file.sync_all().await.map_err(error)?;
    #[cfg(test)]
    faults::pause(&directory).await;
    #[cfg(test)]
    faults::check(base, faults::Phase::BeforePublish)?;
    tokio::fs::rename(&temporary, directory.join("state.json"))
        .await
        .map_err(error)?;
    #[cfg(test)]
    faults::check(base, faults::Phase::AfterPublish).map_err(SaveError::Published)?;
    let sync = async { tokio::fs::File::open(&directory).await?.sync_all().await };
    sync.await
        .map_err(|failure| SaveError::Published(error(failure)))
}

pub(crate) async fn load(base: &Path, root: SessionId) -> Result<Option<Tree>, ToolError> {
    match tokio::fs::read(directory(base, root).join("state.json")).await {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(error),
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(failure) => Err(error(failure)),
    }
}

pub(crate) fn error(error: impl std::fmt::Display) -> ToolError {
    ToolError::Execution(error.to_string())
}

#[cfg(test)]
pub(crate) mod faults {
    use super::*;
    use std::sync::Mutex;
    use tokio::sync::oneshot;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Phase {
        BeforePublish,
        AfterPublish,
    }

    static FAILURES: Mutex<Vec<(PathBuf, Phase, usize)>> = Mutex::new(Vec::new());
    type Pause = (PathBuf, oneshot::Sender<()>, oneshot::Receiver<()>);
    static PAUSES: Mutex<Vec<Pause>> = Mutex::new(Vec::new());

    pub(crate) fn pause_next_publish(
        base: &Path,
        root: SessionId,
    ) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (started, waiting) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        PAUSES
            .lock()
            .unwrap()
            .push((directory(base, root), started, resume));
        (waiting, release)
    }

    pub(super) async fn pause(directory: &Path) {
        let pause = {
            let mut pauses = PAUSES.lock().unwrap();
            pauses
                .iter()
                .position(|(path, _, _)| path == directory)
                .map(|index| pauses.remove(index))
        };
        if let Some((_, started, resume)) = pause {
            let _ = started.send(());
            let _ = resume.await;
        }
    }

    pub(crate) fn fail_after(base: &Path, phase: Phase, saves: usize) {
        FAILURES.lock().unwrap().push((base.into(), phase, saves));
    }

    pub(super) fn check(base: &Path, phase: Phase) -> Result<(), ToolError> {
        let mut failures = FAILURES.lock().unwrap();
        if let Some(index) = failures
            .iter()
            .position(|(path, stage, _)| path == base && *stage == phase)
        {
            if failures[index].2 == 0 {
                failures.remove(index);
                return Err(error("injected state save failure"));
            }
            failures[index].2 -= 1;
        }
        Ok(())
    }
}
