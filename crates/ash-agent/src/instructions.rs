//! Global and cwd instructions, with bounded ordinary-file reads.
use ash_core::{
    AshError, ContextUpdate, Extension, InstructionFile, PrepareContext, PrepareOutput,
};
use std::{
    io::Read,
    path::{Path, PathBuf},
};

pub struct Instructions {
    global_directory: Option<PathBuf>,
    follow_links: bool,
}

impl Instructions {
    pub fn new(global_directory: Option<PathBuf>) -> Self {
        Self {
            global_directory,
            follow_links: true,
        }
    }

    /// Only the registered project's own AGENTS.md, without following symlinks.
    pub fn workspace() -> Self {
        Self {
            global_directory: None,
            follow_links: false,
        }
    }
}

#[async_trait::async_trait]
impl Extension for Instructions {
    fn id(&self) -> &str {
        "instructions"
    }
    fn revalidate_before_tools(&self) -> bool {
        true
    }

    async fn prepare(&self, context: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        let cwd = context.working_directory.to_path_buf();
        let global = self.global_directory.clone();
        let follow_links = self.follow_links;
        let files = tokio::task::spawn_blocking(move || {
            let directories = global
                .as_deref()
                .filter(|directory| *directory != cwd.as_path())
                .into_iter()
                .chain(std::iter::once(cwd.as_path()));
            let mut files = Vec::new();
            for directory in directories {
                files.extend(read_file(directory, follow_links)?);
            }
            Ok::<_, AshError>(files)
        })
        .await
        .map_err(|error| AshError::Config(error.into()))??;
        Ok(PrepareOutput {
            sections: vec![ContextUpdate::Instructions { files }],
            tools: None,
        })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{path}: {source}")]
struct InstructionReadError {
    path: PathBuf,
    #[source]
    source: std::io::Error,
}

const MAX_INSTRUCTION_BYTES: usize = 64 * 1024;

fn read_file(directory: &Path, follow_links: bool) -> std::io::Result<Option<InstructionFile>> {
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
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        let mut flags = OFlags::NONBLOCK;
        if !follow_links {
            flags |= OFlags::NOFOLLOW;
        }
        options.custom_flags(flags.bits() as i32);
    }
    #[cfg(not(unix))]
    if !follow_links && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
        return Err(with_path(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "instructions must not be a symlink",
        )));
    }
    let file = match options.open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(with_path(error)),
    };
    if !file.metadata().map_err(&with_path)?.is_file() {
        return Err(with_path(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "instructions must be a regular file",
        )));
    }
    let mut bytes = Vec::new();
    file.take((MAX_INSTRUCTION_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(&with_path)?;
    let truncated = bytes.len() > MAX_INSTRUCTION_BYTES;
    bytes.truncate(MAX_INSTRUCTION_BYTES);
    let content = match std::str::from_utf8(&bytes) {
        Err(error) if truncated && error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()])
        }
        result => result,
    }
    .map_err(|error| with_path(std::io::Error::new(std::io::ErrorKind::InvalidData, error)))?;
    Ok(Some(InstructionFile {
        path: path.display().to_string(),
        body: format!(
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

    #[cfg(unix)]
    #[tokio::test]
    async fn workspace_instructions_reject_linked_file() {
        let directory = tempfile::tempdir().unwrap();
        let other = directory.path().join("other.md");
        std::fs::write(&other, "linked rules").unwrap();
        std::os::unix::fs::symlink(other, directory.path().join("AGENTS.md")).unwrap();
        let result = Instructions::workspace()
            .prepare(&PrepareContext {
                session_id: ash_core::SessionId::new(),
                turn_id: ash_core::TurnId::new(),
                working_directory: directory.path(),
                cancellation: &ash_core::CancellationToken::new(),
                boundary: ash_core::PrepareBoundary::Start,
            })
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn model_requests_observe_external_edits_and_removal() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("AGENTS.md");
        std::fs::write(&path, "original").unwrap();
        let instructions = Instructions::new(None);
        let cancellation = ash_core::CancellationToken::new();
        let context = |boundary| PrepareContext {
            session_id: ash_core::SessionId::new(),
            turn_id: ash_core::TurnId::new(),
            working_directory: directory.path(),
            cancellation: &cancellation,
            boundary,
        };
        let initial = instructions
            .prepare(&context(ash_core::PrepareBoundary::Start))
            .await
            .unwrap();
        assert!(matches!(
            initial.sections.as_slice(),
            [ContextUpdate::Instructions { files }] if files[0].body == "original"
        ));
        std::fs::write(&path, "edited externally").unwrap();
        let edited = instructions
            .prepare(&context(ash_core::PrepareBoundary::ModelRequest))
            .await
            .unwrap();
        assert!(matches!(
            edited.sections.as_slice(),
            [ContextUpdate::Instructions { files }] if files[0].body == "edited externally"
        ));
        std::fs::remove_file(path).unwrap();
        let removed = instructions
            .prepare(&context(ash_core::PrepareBoundary::ModelRequest))
            .await
            .unwrap();
        assert!(matches!(
            removed.sections.as_slice(),
            [ContextUpdate::Instructions { files }] if files.is_empty()
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn distinct_native_paths_do_not_hide_cwd_instructions() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        let root = tempfile::tempdir().unwrap();
        let global = root.path().join(OsStr::from_bytes(b"rules-\xff"));
        let cwd = root.path().join(OsStr::from_bytes(b"rules-\xfe"));
        for (path, rule) in [(&global, "global rule"), (&cwd, "cwd rule")] {
            std::fs::create_dir(path).unwrap();
            std::fs::write(path.join("AGENTS.md"), rule).unwrap();
        }
        let output = Instructions::new(Some(global))
            .prepare(&PrepareContext {
                session_id: ash_core::SessionId::new(),
                turn_id: ash_core::TurnId::new(),
                working_directory: &cwd,
                cancellation: &ash_core::CancellationToken::new(),
                boundary: ash_core::PrepareBoundary::Start,
            })
            .await
            .unwrap();
        assert!(matches!(
            output.sections.as_slice(),
            [ContextUpdate::Instructions { files }]
                if files.iter().map(|file| file.body.as_str()).eq(["global rule", "cwd rule"])
        ));
    }

    #[test]
    fn truncation_preserves_valid_utf8_at_the_byte_limit() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = "x".repeat(MAX_INSTRUCTION_BYTES - 1);
        std::fs::write(temp.path().join("AGENTS.md"), format!("{prefix}é")).unwrap();

        let file = read_file(temp.path(), true).unwrap().unwrap();
        assert_eq!(
            file.body,
            format!("{prefix}\n[truncated at 64 KiB; read the file for remaining instructions]")
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_a_fifo_without_waiting_for_its_writer() {
        use std::{os::unix::fs::OpenOptionsExt, sync::mpsc, time::Duration};

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("AGENTS.md");
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            &path,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        )
        .unwrap();
        let writer = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
            .open(&path)
            .unwrap();
        let directory = temp.path().to_path_buf();
        let (send, receive) = mpsc::channel();
        let worker = std::thread::spawn(move || send.send(read_file(&directory, true)).unwrap());
        let result = receive.recv_timeout(Duration::from_secs(1));
        // Release a blocked reader even if this regression returns.
        drop(writer);
        worker.join().unwrap();
        let error = result
            .expect("reading instructions must not block")
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains(path.to_str().unwrap()));
    }

    #[test]
    fn read_errors_include_the_instruction_path_and_preserve_the_source() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("AGENTS.md");
        std::fs::create_dir(&path).unwrap();
        let error = read_file(temp.path(), true).unwrap_err();
        assert!(error.to_string().contains(path.to_str().unwrap()));
        let contextual = error
            .get_ref()
            .unwrap()
            .downcast_ref::<InstructionReadError>()
            .unwrap();
        assert_eq!(error.kind(), contextual.source.kind());
        assert!(std::error::Error::source(contextual).is_some());
    }
}
