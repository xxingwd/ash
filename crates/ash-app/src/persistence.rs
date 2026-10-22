use std::{io::Write, path::Path};

use anyhow::{Context, Result};

/// Sync the contents before atomically replacing a configuration file.
pub(crate) fn replace_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let directory = path
        .parent()
        .context("replacement path has no parent directory")?;
    std::fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}
