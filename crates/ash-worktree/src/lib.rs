//! Independent Git worktree provider plugin for Ash sessions.

mod git;

use ash_app::plugin::{Context, Plugin, WorktreeProvider};
use ash_core::AshError;
use std::{path::Path, sync::Arc};

/// Creates and verifies independent Git worktrees for new session branches.
#[derive(Clone, Copy, Debug, Default)]
pub struct GitWorktree;

#[async_trait::async_trait]
impl WorktreeProvider for GitWorktree {
    async fn create(
        &self,
        project: &Path,
        directory: &Path,
        branch: &str,
        base: Option<&str>,
    ) -> Result<(), AshError> {
        git::create(project, directory, branch, base).await
    }

    async fn list(&self, project: &Path) -> Result<Vec<(std::path::PathBuf, String)>, AshError> {
        git::list(project).await
    }

    async fn remove(&self, project: &Path, directory: &Path, branch: &str) -> Result<(), AshError> {
        git::remove(project, directory, branch).await
    }

    async fn verify(&self, project: &Path, directory: &Path, branch: &str) -> Result<(), AshError> {
        git::verify(project, directory, branch).await
    }
}

impl Plugin for GitWorktree {
    fn name(&self) -> &'static str {
        "git_worktree"
    }

    fn setup(&mut self, ctx: &mut Context<'_>) -> Result<(), AshError> {
        ctx.worktrees(Arc::new(GitWorktree))?;
        Ok(())
    }
}
