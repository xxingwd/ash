//! Net workspace diff for one assistant execution.
//!
//! The recorder is installed only on that execution's agent clone. The shared
//! environment never holds it. Git uses a private index and object directory;
//! a missing repository records only paths named by `write` and `edit`.

mod copy;
mod git;
mod path;

use ash_agent::Agent;
use ash_core::{
    CancellationToken, FileChange, FileChangeStats, FileChangeStatus, FileChanges, MessageId, Tool,
    ToolContext, ToolError, ToolOutput,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::Duration,
};

pub(crate) const FILE_LIST_LIMIT: usize = 500;
pub(crate) const FILE_COPY_LIMIT: u64 = 2 * 1024 * 1024;
pub(crate) const PATCH_LIMIT: usize = 256 * 1024;
pub(crate) const GIT_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const GIT_OUTPUT_LIMIT: usize = 8 * 1024 * 1024;
/// Same bound as the workspace diff preview.
pub(crate) const LINE_DIFF_DEADLINE: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredFileChange {
    pub summary: FileChange,
    pub patch: Option<String>,
}

impl StoredFileChange {
    pub(super) fn record(
        path: impl Into<String>,
        previous_path: Option<String>,
        status: FileChangeStatus,
        stats: FileChangeStats,
        patch: Option<String>,
    ) -> Self {
        Self {
            summary: FileChange {
                path: path.into(),
                previous_path,
                status,
                stats,
            },
            patch,
        }
    }
}

pub(crate) fn summarize(changes: &[StoredFileChange]) -> Option<FileChanges> {
    FileChanges::summarize(
        changes
            .iter()
            .map(|change| change.summary.clone())
            .collect(),
        FILE_LIST_LIMIT,
    )
}

#[derive(Debug)]
pub(super) enum SnapshotError {
    /// `git` is missing, or `rev-parse` says this is not a repository.
    RepositoryUnavailable,
    /// Command output passed the byte limit. A patch treats this as no patch;
    /// any other command abandons the snapshot.
    OutputExceeded,
    Failed(String),
}

impl std::fmt::Display for SnapshotError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RepositoryUnavailable => write!(formatter, "git repository is unavailable"),
            Self::OutputExceeded => write!(formatter, "git output exceeded the limit"),
            Self::Failed(message) => write!(formatter, "{message}"),
        }
    }
}

impl std::error::Error for SnapshotError {}

impl From<std::io::Error> for SnapshotError {
    fn from(error: std::io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

pub(crate) struct Recording {
    project: PathBuf,
    copies_dir: PathBuf,
    path_copies: Mutex<BTreeMap<PathBuf, Arc<OnceLock<copy::SavedCopy>>>>,
    git_targets: Mutex<BTreeSet<String>>,
    git: Option<git::GitBaseline>,
    shutdown: CancellationToken,
    _temp: tempfile::TempDir,
}

impl Recording {
    pub async fn begin(
        data_dir: &Path,
        project: &Path,
        message_id: MessageId,
        shutdown: CancellationToken,
    ) -> Result<Arc<Self>, SnapshotError> {
        let parent = data_dir.join("file-changes");
        std::fs::create_dir_all(&parent)?;
        let temp = tempfile::Builder::new()
            .prefix(&format!("{message_id}-"))
            .tempdir_in(parent)?;
        if shutdown.is_cancelled() {
            return Err(SnapshotError::Failed("shutdown".into()));
        }
        let project = std::fs::canonicalize(project)?;
        let git = match git::find_repository(&project, &shutdown).await? {
            Some(root) => Some(git::write_baseline(temp.path(), root, &shutdown).await?),
            None => None,
        };
        Ok(Arc::new(Self {
            project,
            copies_dir: temp.path().join("copies"),
            path_copies: Mutex::new(BTreeMap::new()),
            git_targets: Mutex::new(BTreeSet::new()),
            git,
            shutdown,
            _temp: temp,
        }))
    }

    /// Replace `write` and `edit` on this agent clone. Definitions stay unchanged.
    pub fn wrap_write_and_edit(self: &Arc<Self>, agent: Agent) -> Agent {
        agent.map_tools(|inner| {
            if matches!(inner.name(), "write" | "edit") {
                Arc::new(RecordingTool {
                    inner,
                    recorder: Arc::clone(self),
                })
            } else {
                inner
            }
        })
    }

    pub async fn collect_changes(&self) -> Option<Vec<StoredFileChange>> {
        if self.shutdown.is_cancelled() {
            tracing::warn!("file change snapshot skipped during shutdown");
            return None;
        }
        match self.collect_diff().await {
            Ok(changes) => Some(changes),
            Err(error) => {
                tracing::warn!(%error, "file change snapshot abandoned");
                None
            }
        }
    }

    async fn copy_before_edit(
        self: &Arc<Self>,
        requested: &Path,
        ctx: &ToolContext,
    ) -> Result<(), ToolError> {
        let recorder = Arc::clone(self);
        let path = path::resolve(&self.project, requested);
        if let Some(baseline) = &self.git {
            match git::target_coverage(baseline, &path, &ctx.cancellation).await {
                Ok(Some(path)) => {
                    lock(&self.git_targets).insert(path);
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, "git target coverage lookup failed"),
            }
        }
        let cancellation = ctx.cancellation.clone();
        let deadline = ctx
            .deadline
            .unwrap_or_else(|| std::time::Instant::now() + GIT_TIMEOUT);
        let joined = ctx
            .run(tokio::task::spawn_blocking(move || {
                let saved =
                    Arc::clone(lock(&recorder.path_copies).entry(path.clone()).or_default());
                saved.get_or_init(|| {
                    copy::save_copy(&path, &recorder.copies_dir, &cancellation, deadline)
                });
            }))
            .await?;
        if let Err(error) = joined {
            tracing::warn!(%error, "file change baseline copy failed");
        }
        Ok(())
    }

    async fn collect_diff(&self) -> Result<Vec<StoredFileChange>, SnapshotError> {
        let snapshot = match &self.git {
            Some(baseline) => Some(git::diff_baseline(baseline, &self.shutdown).await?),
            None => None,
        };
        let copies = {
            let mut guard = lock(&self.path_copies);
            std::mem::take(&mut *guard)
                .into_iter()
                .filter_map(|(path, saved)| Some((path, saved.get()?.clone())))
                .collect()
        };
        let project = self.project.clone();
        let covered = {
            let mut covered = snapshot
                .as_ref()
                .map(|snapshot| snapshot.covered.clone())
                .unwrap_or_default();
            covered.extend(lock(&self.git_targets).iter().cloned());
            covered
        };
        let shutdown = self.shutdown.clone();
        let copy_changes = tokio::task::spawn_blocking(move || {
            copy::diff_uncovered_copies(&project, copies, &covered, &shutdown)
        })
        .await
        .map_err(|error| SnapshotError::Failed(error.to_string()))?;
        let mut changes = snapshot
            .map(|snapshot| snapshot.changes)
            .unwrap_or_default();
        changes.extend(copy_changes);
        changes.sort_by(|left, right| left.summary.path.cmp(&right.summary.path));
        Ok(changes)
    }
}

struct RecordingTool {
    inner: Arc<dyn Tool>,
    recorder: Arc<Recording>,
}

#[async_trait::async_trait]
impl Tool for RecordingTool {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn description(&self) -> &str {
        self.inner.description()
    }
    fn preview(&self, arguments: &serde_json::Value) -> ash_core::ToolPreview {
        self.inner.preview(arguments)
    }
    fn finish_preview(&self, preview: &mut ash_core::ToolPreview, output: &ToolOutput) {
        self.inner.finish_preview(preview, output);
    }
    fn instructions(&self) -> Option<&str> {
        self.inner.instructions()
    }
    fn timeout(&self) -> ash_core::ToolTimeout {
        self.inner.timeout()
    }
    fn acquires_tool_permit(&self) -> bool {
        self.inner.acquires_tool_permit()
    }
    fn parameters_schema(&self) -> serde_json::Value {
        self.inner.parameters_schema()
    }
    fn definition(&self) -> ash_core::ToolDefinition {
        self.inner.definition()
    }
    fn targets(&self, args: &serde_json::Value) -> Result<Vec<PathBuf>, ToolError> {
        self.inner.targets(args)
    }
    async fn execute(
        &self,
        ctx: ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        for path in self.inner.targets(&args)? {
            self.recorder.copy_before_edit(&path, &ctx).await?;
        }
        self.inner.execute(ctx, args).await
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn recording_uses_declared_paths_before_a_tool_changes_them() {
        let project = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let path = project.path().join("declared.txt");
        std::fs::write(&path, "old\n").unwrap();
        let inner = ash_core::define_tool_with_options(
            "write",
            "Write a declared destination",
            ash_core::ToolOptions {
                timeout: ash_core::ToolTimeout::Disabled,
                ..Default::default()
            },
            |ctx, args: serde_json::Value| async move {
                ctx.run(tokio::fs::write(
                    args["destination"].as_str().unwrap(),
                    "new\n",
                ))
                .await?
                .map_err(|error| ToolError::Execution(error.to_string()))?;
                Ok::<_, ToolError>(ToolOutput::from("written"))
            },
        )
        .unwrap();
        let inner = ash_core::with_tool_targets(inner, |args: &serde_json::Value| {
            vec![PathBuf::from(args["destination"].as_str().unwrap())]
        });
        let args = serde_json::json!({"destination": path});
        let recorder = Recording::begin(
            data.path(),
            project.path(),
            MessageId::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let tool = RecordingTool { inner, recorder };
        assert_eq!(tool.targets(&args).unwrap(), [path]);
        assert_eq!(tool.timeout(), ash_core::ToolTimeout::Disabled);
        assert_eq!(tool.definition().name, "write");
        let ctx = ToolContext {
            session_id: ash_core::SessionId::new(),
            message_id: MessageId::new(),
            part_id: ash_core::PartId::new(),
            cancellation: CancellationToken::new(),
            deadline: None,
        };
        tool.execute(ctx, args).await.unwrap();
        let changes = tool.recorder.collect_changes().await.unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].summary.path, "declared.txt");
        assert_eq!(changes[0].summary.stats.lines(), Some((1, 1)));
        let patch = changes[0].patch.as_deref().unwrap();
        assert!(patch.contains("-old\n+new\n"));
    }

    #[test]
    fn empty_summary_is_absent_and_totals_survive_the_list_limit() {
        assert!(FileChanges::summarize(Vec::new(), 1).is_none());
        let files = (0..3)
            .map(|index| FileChange {
                path: index.to_string(),
                previous_path: None,
                status: FileChangeStatus::Modified,
                stats: ash_core::FileChangeStats::Lines {
                    added: 2,
                    deleted: 1,
                },
            })
            .collect();
        let summary = FileChanges::summarize(files, 2).unwrap();
        assert_eq!(summary.total, 3);
        assert_eq!(summary.files.len(), 2);
        assert_eq!((summary.added, summary.deleted), (6, 3));
        assert!(summary.is_record());
    }
}
