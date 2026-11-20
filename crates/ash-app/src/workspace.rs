//! A referenced Project supplies execution resources, not Session ownership or authority.
use crate::storage::Result;
use ash_core::AshError;
use std::path::{Path, PathBuf};

/// Registration fixes a canonical directory; a later symlink retarget must not redirect it.
/// Run this on a blocking worker.
pub(crate) fn validate_directory(directory: &Path) -> Result<()> {
    let resolved = crate::project::canonical_working_dir(directory.to_path_buf())
        .map_err(|error| AshError::Config(error.into()))?;
    if resolved != directory {
        return Err(AshError::Config(
            format!(
                "workspace directory changed: {} resolves to {}",
                directory.display(),
                resolved.display()
            )
            .into(),
        ));
    }
    Ok(())
}

/// Run the creation preflight outside Runtime, before submitting final admission.
pub(crate) async fn preflight(directory: PathBuf) -> Result<()> {
    tokio::task::spawn_blocking(move || validate_directory(&directory))
        .await
        .map_err(|error| AshError::Config(error.into()))?
}
