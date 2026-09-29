//! Shared discovery and bounded reading of repository instructions.
use std::{
    io::Read,
    path::{Path, PathBuf},
};

use crate::RepositoryInstruction;

const MAX_INSTRUCTION_BYTES: usize = 64 * 1024;

/// The repository-root-to-directory chain; without a repository, only directory.
pub fn project_directories(directory: &Path) -> Vec<PathBuf> {
    let root = directory
        .ancestors()
        .find(|path| path.join(".git").exists())
        .unwrap_or(directory);
    let mut directories = directory
        .ancestors()
        .take_while(|path| *path != root)
        .map(Path::to_path_buf)
        .collect::<Vec<_>>();
    directories.push(root.to_path_buf());
    directories.reverse();
    directories
}

pub fn read_instruction(directory: &Path) -> std::io::Result<Option<RepositoryInstruction>> {
    let path = directory.join("AGENTS.md");
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take((MAX_INSTRUCTION_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    let truncated = bytes.len() > MAX_INSTRUCTION_BYTES;
    bytes.truncate(MAX_INSTRUCTION_BYTES);
    if let Err(error) = std::str::from_utf8(&bytes) {
        if truncated && error.error_len().is_none() {
            bytes.truncate(error.valid_up_to());
        } else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{}: {error}", path.display()),
            ));
        }
    }
    let content = String::from_utf8(bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    Ok(Some(RepositoryInstruction {
        path,
        scope: directory.to_path_buf(),
        content: format!(
            "{}{}",
            content.trim(),
            if truncated {
                "\n[truncated at 64 KiB; read the file for remaining instructions]"
            } else {
                ""
            }
        ),
    }))
}
