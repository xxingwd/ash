//! Shared discovery and bounded reading of repository instructions.
use std::{
    io::Read,
    path::{Path, PathBuf},
};

use ash_core::RepositoryInstruction;

#[derive(Debug, thiserror::Error)]
#[error("{path}: {source}")]
struct InstructionReadError {
    path: PathBuf,
    #[source]
    source: std::io::Error,
}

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
    let with_path = |source: std::io::Error| {
        std::io::Error::new(
            source.kind(),
            InstructionReadError {
                path: path.clone(),
                source,
            },
        )
    };
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(with_path(error)),
    };
    let mut bytes = Vec::new();
    file.take((MAX_INSTRUCTION_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(&with_path)?;
    let truncated = bytes.len() > MAX_INSTRUCTION_BYTES;
    bytes.truncate(MAX_INSTRUCTION_BYTES);
    if let Err(error) = std::str::from_utf8(&bytes) {
        if truncated && error.error_len().is_none() {
            bytes.truncate(error.valid_up_to());
        } else {
            return Err(with_path(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                error,
            )));
        }
    }
    let content = String::from_utf8(bytes)
        .map_err(|error| with_path(std::io::Error::new(std::io::ErrorKind::InvalidData, error)))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_errors_include_the_instruction_path_and_preserve_the_source() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("AGENTS.md");
        std::fs::create_dir(&path).unwrap();
        let error = read_instruction(temp.path()).unwrap_err();
        assert!(error.to_string().contains(path.to_str().unwrap()));
        let contextual = error
            .get_ref()
            .unwrap()
            .downcast_ref::<InstructionReadError>()
            .unwrap();
        assert_eq!(error.kind(), contextual.source.kind());
        assert!(std::error::Error::source(contextual).is_some());
    }

    #[test]
    fn returns_directories_from_project_root_to_working_directory() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let working_dir = project.join("src/module");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        std::fs::create_dir_all(&working_dir).unwrap();

        assert_eq!(
            project_directories(&working_dir),
            vec![project.clone(), project.join("src"), working_dir]
        );
    }

    #[test]
    fn uses_working_directory_when_project_root_is_unknown() {
        let temp = tempfile::tempdir().unwrap();
        let working_dir = temp.path().join("workspace");
        std::fs::create_dir_all(&working_dir).unwrap();

        assert_eq!(project_directories(&working_dir), vec![working_dir]);
    }
}
