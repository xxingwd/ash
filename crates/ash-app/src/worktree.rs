//! The session owns a stable working directory, not the Git repository. Only the
//! optional provider interprets branch names or invokes Git.
use ash_core::{AppError, AshError, SessionId};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::{Mutex, OwnedMutexGuard};

#[derive(
    Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GitBranch {
    Current {},
    New {
        name: String,
        /// Full local or remote-tracking branch ref. Omit to use the project's HEAD.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<String>,
    },
}

impl Default for GitBranch {
    fn default() -> Self {
        Self::Current {}
    }
}

#[async_trait::async_trait]
pub trait WorktreeProvider: Send + Sync {
    async fn create(
        &self,
        project: &Path,
        directory: &Path,
        branch: &str,
        base: Option<&str>,
    ) -> Result<(), AshError>;
    async fn list(&self, project: &Path) -> Result<Vec<(PathBuf, String)>, AshError>;
    async fn remove(&self, project: &Path, directory: &Path, branch: &str) -> Result<(), AshError>;
    async fn verify(&self, project: &Path, directory: &Path, branch: &str) -> Result<(), AshError>;
}

#[derive(Clone)]
pub(crate) struct Worktrees {
    provider: Arc<dyn WorktreeProvider>,
    data: PathBuf,
    pub gate: Arc<Mutex<()>>,
}

pub(crate) enum PreparedBranch {
    Current,
    Replay {
        name: String,
        base: Option<String>,
    },
    New {
        project: PathBuf,
        name: String,
        base: Option<String>,
        path: PathBuf,
        _guard: OwnedMutexGuard<()>,
    },
}

impl Worktrees {
    pub fn new(provider: Arc<dyn WorktreeProvider>, data: PathBuf) -> Self {
        Self {
            provider,
            data,
            gate: Arc::default(),
        }
    }

    pub fn required(value: Option<&Self>) -> Result<&Self, AshError> {
        value.ok_or_else(|| AshError::Config("Git worktree 插件未启用".into()))
    }

    pub async fn create(
        &self,
        project: PathBuf,
        id: SessionId,
        name: String,
        base: Option<String>,
        guard: OwnedMutexGuard<()>,
    ) -> Result<PreparedBranch, AshError> {
        let root = tokio::fs::canonicalize(&self.data)
            .await
            .map_err(|e| AshError::Config(e.into()))?
            .join("worktrees");
        tokio::fs::create_dir_all(&root)
            .await
            .map_err(|e| AshError::Config(e.into()))?;
        if tokio::fs::canonicalize(&root)
            .await
            .map_err(|e| AshError::Config(e.into()))?
            != root
        {
            return Err(AppError::Forbidden.into());
        }
        let path = root.join(id.to_string());
        self.provider
            .create(&project, &path, &name, base.as_deref())
            .await?;
        self.provider.verify(&project, &path, &name).await?;
        Ok(PreparedBranch::New {
            project,
            name,
            base,
            path,
            _guard: guard,
        })
    }

    pub async fn verify(&self, project: &Path, path: &Path, name: &str) -> Result<(), AshError> {
        self.provider.verify(project, path, name).await
    }
}

#[derive(serde::Serialize)]
pub struct UnusedWorktree {
    pub worktree_id: SessionId,
    pub directory: PathBuf,
    pub branch: String,
}

impl crate::App {
    pub async fn verify_worktree(&self, session: SessionId) -> Result<(), AshError> {
        self.ensure_open()?;
        self.store
            .execution_workspace(session)
            .await?
            .directory(self.resources.host.sources.worktrees.as_ref())
            .await?;
        Ok(())
    }

    pub async fn unused_worktrees(
        &self,
        project: ash_core::ProjectId,
    ) -> Result<Vec<UnusedWorktree>, AshError> {
        let trees = Worktrees::required(self.resources.host.sources.worktrees.as_ref())?;
        let project = self.listed_project(project).await?;
        let root = tokio::fs::canonicalize(&trees.data)
            .await?
            .join("worktrees");
        let existing = trees.provider.list(&project.directory).await?;
        let used = self.store.workspace_paths().await?;
        Ok(existing
            .into_iter()
            .filter_map(|(directory, branch)| {
                if directory.parent() != Some(root.as_path())
                    || used.iter().any(|p| p.starts_with(&directory))
                {
                    return None;
                }
                let worktree_id: SessionId = directory.file_name()?.to_str()?.parse().ok()?;
                if directory != root.join(worktree_id.to_string()) {
                    return None;
                }
                Some(UnusedWorktree {
                    worktree_id,
                    directory,
                    branch,
                })
            })
            .collect())
    }

    /// Accept only an Ash creation ID. A client cannot supply a removal path.
    pub async fn remove_worktree(
        &self,
        project: ash_core::ProjectId,
        id: SessionId,
        branch: &str,
    ) -> Result<(), AshError> {
        let trees = Worktrees::required(self.resources.host.sources.worktrees.as_ref())?;
        let _guard = trees.gate.lock().await;
        let project = self.listed_project(project).await?;
        let directory = tokio::fs::canonicalize(&trees.data)
            .await?
            .join("worktrees")
            .join(id.to_string());
        if self
            .store
            .workspace_paths()
            .await?
            .iter()
            .any(|p| p.starts_with(&directory))
        {
            return Err(AshError::Config(
                "仍有会话或项目使用该工作树，请先解除引用。".into(),
            ));
        }
        if !self.terminals(project.id).await?.is_empty() {
            return Err(AshError::Config(
                "请先结束该项目的终端，再移除工作树。".into(),
            ));
        }
        trees
            .provider
            .remove(&project.directory, &directory, branch)
            .await
    }
}
