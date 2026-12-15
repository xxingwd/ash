use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use ash_core::{CancellationToken, ToolError};
use ignore::WalkBuilder;

const IO_BUFFER_BYTES: usize = 8 * 1024;

pub struct WorkspacePath {
    full_path: PathBuf,
}

pub struct SearchPath {
    workspace: PathBuf,
    full_path: PathBuf,
}

/// Filesystem operations rooted at one workspace.
pub(crate) struct Workspace {
    root: PathBuf,
}

impl Workspace {
    pub(crate) fn new(root: impl AsRef<Path>) -> Result<Arc<Self>, ToolError> {
        let requested = root.as_ref();
        let root = std::fs::canonicalize(requested).map_err(|error| {
            ToolError::Execution(format!(
                "cannot resolve working directory {}: {error}",
                requested.display()
            ))
        })?;
        Ok(Arc::new(Self { root }))
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn path(&self, requested: &str) -> WorkspacePath {
        let requested = Path::new(requested);
        let full_path = if requested.is_absolute() {
            requested.to_path_buf()
        } else {
            self.root.join(requested)
        };
        WorkspacePath { full_path }
    }

    pub(crate) fn search_path(&self, requested: &str) -> Result<SearchPath, ToolError> {
        let path = self.path(requested);
        let full_path = std::fs::canonicalize(path.full_path()).map_err(|error| {
            ToolError::Execution(format!(
                "cannot resolve {}: {error}",
                path.full_path().display()
            ))
        })?;
        Ok(SearchPath {
            workspace: self.root.clone(),
            full_path,
        })
    }
}

/// Resolve an explicit working directory relative to the workspace, or use an absolute path.
/// This is not a workspace containment check.
///
/// # Errors
///
/// Returns `ToolError` if the target is inaccessible or is not a directory.
pub async fn resolve_working_directory(root: &Path, requested: &str) -> Result<PathBuf, ToolError> {
    let candidate = root.join(requested);
    run_blocking(move || {
        let resolved = std::fs::canonicalize(&candidate).map_err(|error| {
            ToolError::Execution(format!(
                "cannot access working directory {}: {error}",
                candidate.display()
            ))
        })?;
        if !resolved.is_dir() {
            return Err(ToolError::Execution(format!(
                "working directory is not a directory: {}",
                resolved.display()
            )));
        }
        Ok(resolved)
    })
    .await
}

pub(crate) fn compile_overrides(
    root: &Path,
    pattern: &str,
    kind: &str,
) -> Result<ignore::overrides::Override, ToolError> {
    let mut overrides = ignore::overrides::OverrideBuilder::new(root);
    overrides
        .add(pattern)
        .map_err(|error| ToolError::Execution(format!("invalid {kind} pattern: {error}")))?;
    overrides
        .build()
        .map_err(|error| ToolError::Execution(format!("invalid {kind} pattern: {error}")))
}

pub fn file_walker(root: &Path) -> WalkBuilder {
    let mut builder = WalkBuilder::new(root);
    builder
        .follow_links(false)
        .require_git(false)
        .sort_by_file_path(std::cmp::Ord::cmp);
    builder
}

pub fn ensure_running(
    cancellation: &CancellationToken,
    deadline: Instant,
) -> Result<(), ToolError> {
    if cancellation.is_cancelled() {
        return Err(ToolError::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(ToolError::DeadlineExceeded);
    }
    Ok(())
}

pub fn read_all(
    reader: &mut impl Read,
    cancellation: &CancellationToken,
    deadline: Instant,
) -> Result<Vec<u8>, ToolError> {
    read_limited(reader, usize::MAX, cancellation, deadline)
}

/// Read at most `max_bytes`, checking cancellation and the deadline between chunks.
///
/// Returns an error for cancelled, expired, oversized or failed reads.
pub fn read_limited(
    reader: &mut impl Read,
    max_bytes: usize,
    cancellation: &CancellationToken,
    deadline: Instant,
) -> Result<Vec<u8>, ToolError> {
    let mut output = Vec::new();
    let mut buffer = [0_u8; IO_BUFFER_BYTES];
    loop {
        ensure_running(cancellation, deadline)?;
        let count = reader
            .read(&mut buffer)
            .map_err(|error| ToolError::Execution(format!("cannot read file: {error}")))?;
        if count == 0 {
            return Ok(output);
        }
        if output.len().saturating_add(count) > max_bytes {
            return Err(ToolError::Execution(format!(
                "file exceeds the {} read limit",
                crate::truncate::format_size(max_bytes)
            )));
        }
        output.extend_from_slice(&buffer[..count]);
    }
}

fn write_all(
    writer: &mut impl Write,
    content: &[u8],
    cancellation: &CancellationToken,
    deadline: Instant,
) -> Result<(), ToolError> {
    for chunk in content.chunks(IO_BUFFER_BYTES) {
        ensure_running(cancellation, deadline)?;
        writer
            .write_all(chunk)
            .map_err(|error| ToolError::Execution(format!("cannot write file: {error}")))?;
    }
    Ok(())
}

impl SearchPath {
    #[cfg(test)]
    pub(crate) fn new(root: &Path, requested: &str) -> Result<Self, ToolError> {
        Workspace::new(root)?.search_path(requested)
    }

    pub(crate) fn full_path(&self) -> &Path {
        &self.full_path
    }

    pub(crate) fn relative(&self, path: &Path) -> PathBuf {
        // Searches outside the workspace keep their absolute paths.
        path.strip_prefix(&self.workspace)
            .unwrap_or(path)
            .to_path_buf()
    }
}

/// Open a regular file without blocking on special files, honoring cancellation and a deadline.
///
/// Returns an error for non-regular paths, cancelled or expired operations, and failed opens.
pub fn open_regular(
    path: &Path,
    operation: &str,
    cancellation: &CancellationToken,
    deadline: Instant,
) -> Result<std::fs::File, ToolError> {
    ensure_running(cancellation, deadline)?;
    let inspect = |error| ToolError::Execution(format!("cannot {operation} file: {error}"));
    let reject = || ToolError::Execution(format!("{operation} path is not a regular file"));
    if !std::fs::metadata(path).map_err(inspect)?.is_file() {
        return Err(reject());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    ensure_running(cancellation, deadline)?;
    let file = options.open(path).map_err(inspect)?;
    if !file.metadata().map_err(inspect)?.is_file() {
        return Err(reject());
    }
    Ok(file)
}

impl WorkspacePath {
    #[cfg(test)]
    pub(crate) fn new(root: &Path, requested: &str) -> Result<Self, ToolError> {
        Ok(Workspace::new(root)?.path(requested))
    }

    pub(crate) fn full_path(&self) -> &Path {
        &self.full_path
    }

    /// Check both the path and opened handle. Nonblocking open prevents a FIFO
    /// substituted between those checks from trapping the blocking worker.
    pub(crate) fn open_regular(
        &self,
        operation: &str,
        cancellation: &CancellationToken,
        deadline: Instant,
    ) -> Result<std::fs::File, ToolError> {
        open_regular(&self.full_path, operation, cancellation, deadline)
    }

    /// Resolve an existing target before reading and replacing it. Reject broken
    /// symlinks rather than silently replacing the link itself.
    pub(crate) fn write_target(&self) -> std::io::Result<Self> {
        match std::fs::canonicalize(&self.full_path) {
            Ok(full_path) => Ok(Self { full_path }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if std::fs::symlink_metadata(&self.full_path)
                    .is_ok_and(|metadata| metadata.file_type().is_symlink())
                {
                    return Err(error);
                }
                Ok(Self {
                    full_path: self.full_path.clone(),
                })
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn atomic_write(
        &self,
        content: &[u8],
        permissions: Option<std::fs::Permissions>,
        cancellation: &CancellationToken,
        deadline: Instant,
    ) -> Result<Option<PathBuf>, ToolError> {
        ensure_running(cancellation, deadline)?;
        let parent = self.full_path.parent().unwrap_or_else(|| Path::new(""));
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(write_error)?;
        }
        ensure_running(cancellation, deadline)?;

        let destination = parent
            .canonicalize()
            .ok()
            .and_then(|parent| self.full_path.file_name().map(|name| parent.join(name)));
        let permissions = self.prepare_permissions(permissions)?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(".ash-write-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Builder applies umask, matching OpenOptions::create_new.
            builder.permissions(std::fs::Permissions::from_mode(0o666));
        }
        let mut temporary = builder.tempfile_in(parent).map_err(write_error)?;
        if let Some(permissions) = permissions {
            temporary
                .as_file()
                .set_permissions(permissions)
                .map_err(write_error)?;
        }
        write_all(&mut temporary, content, cancellation, deadline)?;
        ensure_running(cancellation, deadline)?;
        temporary.as_file().sync_all().map_err(write_error)?;
        ensure_running(cancellation, deadline)?;
        temporary
            .persist(&self.full_path)
            .map_err(|error| write_error(error.error))?;
        Ok(destination)
    }

    fn prepare_permissions(
        &self,
        permissions: Option<std::fs::Permissions>,
    ) -> Result<Option<std::fs::Permissions>, ToolError> {
        if let Some(permissions) = permissions {
            return Ok(Some(permissions));
        }
        match std::fs::metadata(&self.full_path) {
            Ok(metadata) => Ok(Some(metadata.permissions())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(write_error(error)),
        }
    }
}

fn write_error(error: std::io::Error) -> ToolError {
    ToolError::Execution(format!("cannot write file: {error}"))
}

pub async fn run_blocking<T>(
    operation: impl FnOnce() -> Result<T, ToolError> + Send + 'static,
) -> Result<T, ToolError>
where
    T: Send + 'static,
{
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|error| ToolError::Execution(format!("filesystem task failed: {error}")))?
}

/// Serialize built-in edits and writes within this process, including across
/// workspaces. The blocking task owns the guard even if its caller is dropped.
/// External programs and shell commands are not covered by this lock.
pub(crate) async fn run_file_mutation<T: Send + 'static>(
    cancellation: CancellationToken,
    deadline: Instant,
    operation: impl FnOnce(CancellationToken, Instant) -> Result<T, ToolError> + Send + 'static,
) -> Result<T, ToolError> {
    static WRITES: std::sync::LazyLock<Arc<tokio::sync::Mutex<()>>> =
        std::sync::LazyLock::new(|| Arc::new(tokio::sync::Mutex::new(())));
    let guard = tokio::select! {
        biased;
        () = cancellation.cancelled() => return Err(ToolError::Cancelled),
        () = tokio::time::sleep_until(deadline.into()) => return Err(ToolError::DeadlineExceeded),
        guard = Arc::clone(&WRITES).lock_owned() => guard,
    };
    run_tool_blocking(cancellation, deadline, move |cancellation, deadline| {
        let _guard = guard;
        operation(cancellation, deadline)
    })
    .await
}

pub async fn run_tool_blocking<T>(
    cancellation: CancellationToken,
    deadline: Instant,
    operation: impl FnOnce(CancellationToken, Instant) -> Result<T, ToolError> + Send + 'static,
) -> Result<T, ToolError>
where
    T: Send + 'static,
{
    ensure_running(&cancellation, deadline)?;
    tokio::task::spawn_blocking(move || operation(cancellation, deadline))
        .await
        .map_err(|error| ToolError::Execution(format!("filesystem task failed: {error}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use std::time::{Duration, Instant};

    #[tokio::test]
    async fn dropping_mutation_wait_keeps_lock_until_blocking_work_finishes() {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let deadline = Instant::now() + Duration::from_secs(30);
        let first = tokio::spawn(run_file_mutation(
            CancellationToken::new(),
            deadline,
            move |_, _| {
                let _ = started_tx.send(());
                release_rx.recv().unwrap();
                Ok(())
            },
        ));
        started_rx.await.unwrap();
        first.abort();
        let second = run_file_mutation(CancellationToken::new(), deadline, |_, _| Ok(()));
        tokio::pin!(second);
        let waiting = tokio::time::timeout(Duration::from_millis(20), &mut second).await;
        release_tx.send(()).unwrap();
        assert!(waiting.is_err());
        second.await.unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn atomic_creation_preserves_normal_file_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let normal = std::fs::File::create(root.path().join("normal")).unwrap();
        let path = WorkspacePath::new(root.path(), "atomic").unwrap();
        path.atomic_write(
            b"content",
            None,
            &CancellationToken::new(),
            Instant::now() + Duration::from_secs(60),
        )
        .unwrap();
        assert_eq!(
            std::fs::metadata(path.full_path())
                .unwrap()
                .permissions()
                .mode(),
            normal.metadata().unwrap().permissions().mode()
        );
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
    }

    struct CancellingReader {
        cancellation: CancellationToken,
        read: bool,
    }

    impl Read for CancellingReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            assert!(!self.read, "reader was called after cancellation");
            self.read = true;
            buffer[0] = b'x';
            self.cancellation.cancel();
            Ok(1)
        }
    }

    struct CancellingWriter {
        cancellation: CancellationToken,
        writes: usize,
    }

    impl Write for CancellingWriter {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            assert_eq!(self.writes, 0, "writer was called after cancellation");
            self.writes += 1;
            self.cancellation.cancel();
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn ensure_running_rejects_cancellation() {
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        assert!(matches!(
            ensure_running(&cancellation, Instant::now() + Duration::from_mins(1)),
            Err(ToolError::Cancelled)
        ));
    }

    #[test]
    fn ensure_running_rejects_expired_deadline() {
        assert!(matches!(
            ensure_running(&CancellationToken::new(), Instant::now()),
            Err(ToolError::DeadlineExceeded)
        ));
    }

    #[test]
    fn read_limited_rejects_input_over_the_byte_budget() {
        let cancellation = CancellationToken::new();
        let mut reader = std::io::Cursor::new(vec![b'x'; 16]);

        let error = read_limited(
            &mut reader,
            8,
            &cancellation,
            Instant::now() + Duration::from_mins(1),
        )
        .unwrap_err();

        assert!(matches!(
            error,
            ToolError::Execution(message) if message == "file exceeds the 8B read limit"
        ));
    }

    #[test]
    fn read_all_stops_between_chunks_when_cancelled() {
        let cancellation = CancellationToken::new();
        let mut reader = CancellingReader {
            cancellation: cancellation.clone(),
            read: false,
        };

        let error = read_all(
            &mut reader,
            &cancellation,
            Instant::now() + Duration::from_mins(1),
        )
        .unwrap_err();

        assert!(matches!(error, ToolError::Cancelled));
    }

    #[test]
    fn write_all_stops_between_chunks_when_cancelled() {
        let cancellation = CancellationToken::new();
        let mut writer = CancellingWriter {
            cancellation: cancellation.clone(),
            writes: 0,
        };

        let error = write_all(
            &mut writer,
            &vec![b'x'; IO_BUFFER_BYTES + 1],
            &cancellation,
            Instant::now() + Duration::from_mins(1),
        )
        .unwrap_err();

        assert!(matches!(error, ToolError::Cancelled));
    }

    #[test]
    fn allows_parent_escape() {
        let root = tempfile::tempdir().unwrap();
        let path = WorkspacePath::new(root.path(), "../secret").unwrap();
        let expected = root.path().join("../secret");
        assert_eq!(path.full_path(), expected);
    }

    #[cfg(unix)]
    #[test]
    fn resolves_parent_components_after_symlinks() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let directory = outside.path().join("nested");
        std::fs::create_dir(&directory).unwrap();
        std::os::unix::fs::symlink(&directory, root.path().join("link")).unwrap();
        std::fs::write(outside.path().join("target.txt"), "outside").unwrap();
        std::fs::write(root.path().join("target.txt"), "inside").unwrap();

        let path = WorkspacePath::new(root.path(), "link/../target.txt").unwrap();
        let search = SearchPath::new(root.path(), "link/../target.txt").unwrap();

        assert_eq!(
            std::fs::read_to_string(path.full_path()).unwrap(),
            "outside"
        );
        assert_eq!(search.full_path(), outside.path().join("target.txt"));
    }

    #[test]
    fn accepts_nested_new_file() {
        let root = tempfile::tempdir().unwrap();
        let path = WorkspacePath::new(root.path(), "src/new/file.rs").unwrap();
        assert_eq!(path.full_path(), root.path().join("src/new/file.rs"));
    }

    #[test]
    fn search_path_resolves_paths_inside_the_workspace() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("src")).unwrap();

        let path = SearchPath::new(root.path(), "src").unwrap();

        assert_eq!(path.full_path(), root.path().join("src"));
        assert_eq!(
            path.relative(&root.path().join("src/lib.rs")),
            Path::new("src/lib.rs")
        );
    }

    #[cfg(unix)]
    #[test]
    fn can_follow_a_symlink_outside_the_workdir() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let link = root.path().join("outside.txt");
        let target = outside.path().join("secret.txt");
        std::fs::write(&target, "secret").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let path = WorkspacePath::new(root.path(), "outside.txt").unwrap();
        assert!(path
            .open_regular(
                "read",
                &CancellationToken::new(),
                Instant::now() + Duration::from_secs(60)
            )
            .is_ok());
        let search = SearchPath::new(root.path(), "outside.txt").unwrap();
        assert_eq!(search.full_path(), std::fs::canonicalize(&target).unwrap());
    }
}
