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
    New { name: String },
}

impl Default for GitBranch {
    fn default() -> Self {
        Self::Current {}
    }
}

#[async_trait::async_trait]
pub trait WorktreeProvider: Send + Sync {
    async fn create(&self, project: &Path, directory: &Path, branch: &str) -> Result<(), AshError>;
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
    Replay(String),
    New {
        project: PathBuf,
        name: String,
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
        guard: OwnedMutexGuard<()>,
    ) -> Result<PreparedBranch, AshError> {
        let base = tokio::fs::canonicalize(&self.data)
            .await
            .map_err(|e| AshError::Config(e.into()))?
            .join("worktrees");
        tokio::fs::create_dir_all(&base)
            .await
            .map_err(|e| AshError::Config(e.into()))?;
        if tokio::fs::canonicalize(&base)
            .await
            .map_err(|e| AshError::Config(e.into()))?
            != base
        {
            return Err(AppError::Forbidden.into());
        }
        let path = base.join(id.to_string());
        self.provider.create(&project, &path, &name).await?;
        self.provider.verify(&project, &path, &name).await?;
        Ok(PreparedBranch::New {
            project,
            name,
            path,
            _guard: guard,
        })
    }

    pub async fn verify(&self, project: &Path, path: &Path, name: &str) -> Result<(), AshError> {
        self.provider.verify(project, path, name).await
    }
}
