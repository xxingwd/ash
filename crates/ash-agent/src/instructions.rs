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
}
impl Instructions {
    pub fn new(global_directory: Option<PathBuf>) -> Self {
        Self { global_directory }
    }
}

#[async_trait::async_trait]
impl Extension for Instructions {
    fn id(&self) -> &str {
        "instructions"
    }
    async fn before_tools(
        &self,
        context: &PrepareContext<'_>,
    ) -> Result<Option<PrepareOutput>, AshError> {
        self.prepare(context).await.map(Some)
    }

    async fn prepare(&self, context: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        let cwd = context.working_directory.to_path_buf();
        let global = self.global_directory.clone();
        let files = tokio::task::spawn_blocking(move || {
            let mut files = Vec::new();
            if let Some(global) = global {
                if let Some(file) = read(&global)? {
                    files.push(file);
                }
            }
            if let Some(file) = read(&cwd)? {
                if !files.iter().any(|previous| previous.path == file.path) {
                    files.push(file);
                }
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

fn read(directory: &Path) -> std::io::Result<Option<InstructionFile>> {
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
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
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

    #[tokio::test]
    async fn model_requests_observe_external_edits_and_removal() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("AGENTS.md");
        std::fs::write(&path, "original").unwrap();
        let instructions = Instructions::new(None);
        let cancellation = ash_core::CancellationToken::new();
        let context = |boundary| PrepareContext {
            session_id: ash_core::SessionId::new(),
            message_id: ash_core::MessageId::new(),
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
        let worker = std::thread::spawn(move || send.send(read(&directory)).unwrap());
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
        let error = read(temp.path()).unwrap_err();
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
