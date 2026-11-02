use std::{
    fmt::Write as _,
    io::{Read, Seek, SeekFrom},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use ash_core::{define_tool_with_options, CancellationToken, Tool, ToolError};
use schemars::JsonSchema;
use serde::Deserialize;
use tokio::process::{Child, Command};

use crate::path::Workspace;
use crate::truncate::{self, LimitKind, DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES};

fn preview(input: &serde_json::Value) -> ash_core::ToolPreview {
    ash_core::ToolPreview::text(input["command"].as_str().unwrap_or_default())
}

#[cfg(test)]
use std::path::Path;

#[derive(Deserialize, JsonSchema)]
struct BashArgs {
    /// Bash command to execute
    command: String,
    /// Directory to run in. Defaults to the current directory.
    cwd: Option<String>,
    /// Timeout in seconds; omitted means no tool-specific timeout
    timeout: Option<f64>,
}

pub fn tool(working_dir: Arc<Workspace>) -> Result<Arc<dyn Tool>, ToolError> {
    define_tool_with_options(
        "bash",
        "Execute a bash command. Each call starts in the current directory. Pass `cwd` only to run in a different directory; do not change directories inside the command. Returns stdout and stderr. Output keeps the last 2000 lines or 50KB; truncated output is saved to a temporary file.",
        ash_core::ToolOptions { preview, ..Default::default() },
        move |ctx, args: BashArgs| {
            let working_dir = Arc::clone(&working_dir);
            let deadline = ctx.require_deadline();
            let cancellation = ctx.cancellation;
            async move {
                run_command(working_dir, args, cancellation, deadline?).await
            }
        },
    )
}

async fn run_command(
    working_dir: Arc<Workspace>,
    args: BashArgs,
    cancellation: CancellationToken,
    deadline: Instant,
) -> Result<String, ToolError> {
    crate::path::ensure_running(&cancellation, deadline)?;
    let timeout = args
        .timeout
        .map(crate::timeout::parse_positive_seconds)
        .transpose()?;
    let cwd = match args.cwd {
        Some(requested) => {
            let working_dir = Arc::clone(&working_dir);
            crate::path::run_blocking(move || working_dir.resolve_dir(&requested)).await?
        }
        None => working_dir.root().to_path_buf(),
    };
    crate::path::ensure_running(&cancellation, deadline)?;
    let output_file = tempfile::Builder::new()
        .prefix("ash-bash-")
        .tempfile()
        .map_err(|error| ToolError::Execution(format!("cannot capture output: {error}")))?;
    let mut command = Command::new("bash");
    command
        .args(["-c", &args.command])
        .current_dir(cwd)
        .stdout(Stdio::from(output_file.as_file().try_clone().map_err(
            |error| ToolError::Execution(format!("cannot capture output: {error}")),
        )?))
        .stderr(Stdio::from(output_file.as_file().try_clone().map_err(
            |error| ToolError::Execution(format!("cannot capture output: {error}")),
        )?))
        .kill_on_drop(true);

    #[cfg(unix)]
    command.process_group(0);
    let mut child = ManagedChild::spawn(&mut command)
        .map_err(|error| ToolError::Execution(format!("failed to execute bash: {error}")))?;

    let remaining = deadline.saturating_duration_since(Instant::now());
    let effective_timeout = timeout.map_or(remaining, |timeout| timeout.min(remaining));
    let output = wait_for_child(&mut child, effective_timeout, &cancellation).await?;
    let rendered = crate::path::run_blocking(move || render_output(output_file)).await?;
    if output.success() {
        Ok(rendered)
    } else {
        Err(ToolError::CommandFailed {
            status: exit_description(output),
            output: rendered,
        })
    }
}

async fn wait_for_child(
    child: &mut ManagedChild,
    timeout: Duration,
    cancellation: &CancellationToken,
) -> Result<std::process::ExitStatus, ToolError> {
    let wait = async { child.wait().await };
    tokio::select! {
        status = wait => status.map_err(|error| {
            ToolError::Execution(format!("failed to execute bash: {error}"))
        }),
        () = tokio::time::sleep(timeout) => {
            child.terminate().await;
            Err(ToolError::Timeout(timeout))
        }
        () = cancellation.cancelled() => {
            child.terminate().await;
            Err(ToolError::Cancelled)
        }
    }
}

fn exit_description(status: std::process::ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return format!("signal {signal}");
        }
    }
    status
        .code()
        .map_or_else(|| "unknown".to_string(), |code| code.to_string())
}

struct ManagedChild {
    child: Child,
    #[cfg(unix)]
    process_group: Option<rustix::process::Pid>,
}

impl ManagedChild {
    fn spawn(command: &mut Command) -> std::io::Result<Self> {
        let child = command.spawn()?;
        #[cfg(unix)]
        let process_group = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(rustix::process::Pid::from_raw);
        Ok(Self {
            child,
            #[cfg(unix)]
            process_group,
        })
    }

    async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let status = self.child.wait().await?;
        self.disarm();
        Ok(status)
    }

    async fn terminate(&mut self) {
        self.kill_processes();
        let _ = self.child.wait().await;
        self.disarm();
    }

    fn kill_processes(&mut self) {
        #[cfg(unix)]
        if let Some(process_group) = self.process_group {
            let _ =
                rustix::process::kill_process_group(process_group, rustix::process::Signal::KILL);
        }
        let _ = self.child.start_kill();
    }

    const fn disarm(&mut self) {
        #[cfg(unix)]
        {
            self.process_group = None;
        }
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        self.kill_processes();
    }
}

fn render_output(mut output: tempfile::NamedTempFile) -> Result<String, ToolError> {
    let length = output.as_file().metadata().map_err(output_error)?.len();
    if length == 0 {
        return Ok("(no output)".into());
    }
    let total_lines = count_lines(output.as_file_mut())?;
    if length <= DEFAULT_MAX_BYTES as u64 && total_lines <= DEFAULT_MAX_LINES {
        return read_entire_output(&mut output);
    }

    let start = length.saturating_sub(DEFAULT_MAX_BYTES as u64);
    let (mut rendered, partial_line, limited_by) = render_tail_window(&mut output, start, length)?;
    let oversized_line = if partial_line {
        Some(oversized_line_length(&mut output, start, length)?)
    } else {
        None
    };
    let path = output
        .into_temp_path()
        .keep()
        .map_err(|error| ToolError::Execution(format!("cannot keep output file: {error}")))?;

    if let Some(line_length) = oversized_line {
        let _ = write!(
            rendered,
            "\n\n[Showing the last {} of an oversized line of {}. Full output: {}]",
            truncate::format_size(rendered.len()),
            truncate::format_size(line_length),
            path.display()
        );
        return Ok(rendered);
    }

    let shown_lines = line_count(rendered.as_bytes());
    let first_line = total_lines.saturating_sub(shown_lines).saturating_add(1);
    let reason = match limited_by {
        Some(LimitKind::Lines) => format!("{DEFAULT_MAX_LINES} line limit"),
        Some(LimitKind::Bytes) | None => {
            format!("{} limit", truncate::format_size(DEFAULT_MAX_BYTES))
        }
    };
    let _ = write!(
        rendered,
        "\n\n[Showing lines {first_line}-{} of {} ({reason}). Full output: {}]",
        total_lines,
        total_lines,
        path.display()
    );
    Ok(rendered)
}

fn read_entire_output(output: &mut tempfile::NamedTempFile) -> Result<String, ToolError> {
    let length = output.as_file().metadata().map_err(output_error)?.len();
    output
        .as_file_mut()
        .seek(SeekFrom::Start(0))
        .map_err(output_error)?;
    let mut bytes = Vec::with_capacity(output_length_usize(length)?);
    output
        .as_file_mut()
        .read_to_end(&mut bytes)
        .map_err(output_error)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Reads the final `DEFAULT_MAX_BYTES` bytes and trims it to a line-boundary
/// tail. Returns the rendered tail, whether its first line was cut mid-line
/// (an oversized line), and which limit triggered the truncation.
fn render_tail_window(
    output: &mut tempfile::NamedTempFile,
    start: u64,
    length: u64,
) -> Result<(String, bool, Option<LimitKind>), ToolError> {
    let mid_line = starts_mid_line(output, start)?;
    output
        .as_file_mut()
        .seek(SeekFrom::Start(start))
        .map_err(output_error)?;
    let mut bytes = Vec::with_capacity(output_length_usize(length - start)?);
    output
        .as_file_mut()
        .read_to_end(&mut bytes)
        .map_err(output_error)?;
    let suffix = String::from_utf8_lossy(&bytes);
    let truncated = truncate::tail(&suffix);
    let mut rendered = truncated.content;
    let mut partial_line = truncated.partial_line;
    let limited_by = truncated.limited_by;
    if mid_line && !truncated.truncated {
        if let Some(newline) = rendered.find('\n') {
            if newline + 1 < rendered.len() {
                rendered.drain(..=newline);
            } else {
                partial_line = true;
            }
        } else {
            partial_line = true;
        }
    }
    Ok((rendered, partial_line, limited_by))
}

/// `start` is inside a line only when the previous byte exists and is not a newline.
fn starts_mid_line(output: &mut tempfile::NamedTempFile, start: u64) -> Result<bool, ToolError> {
    if start == 0 {
        return Ok(false);
    }
    let mut byte = [0_u8; 1];
    output
        .as_file_mut()
        .seek(SeekFrom::Start(start - 1))
        .map_err(output_error)?;
    output
        .as_file_mut()
        .read_exact(&mut byte)
        .map_err(output_error)?;
    Ok(byte[0] != b'\n')
}

/// Byte length of the oversized line that begins at or before `start` and runs
/// until the next newline (or end of file).
fn oversized_line_length(
    output: &mut tempfile::NamedTempFile,
    start: u64,
    file_length: u64,
) -> Result<usize, ToolError> {
    let line_start = previous_newline_offset(output, start)?;
    let line_end = next_newline_offset(output, start, file_length)?;
    output_length_usize(line_end - line_start)
}

/// Offset just after the last newline strictly before `offset` (or 0).
fn previous_newline_offset(
    output: &mut tempfile::NamedTempFile,
    offset: u64,
) -> Result<u64, ToolError> {
    let mut position = offset;
    let mut buffer = [0_u8; 8 * 1024];
    loop {
        let window_start = position.saturating_sub(buffer.len() as u64);
        // The window is at most `buffer.len()` bytes, so this cannot truncate.
        #[allow(clippy::cast_possible_truncation)]
        let window_len = (position - window_start) as usize;
        if window_len == 0 {
            return Ok(0);
        }
        output
            .as_file_mut()
            .seek(SeekFrom::Start(window_start))
            .map_err(output_error)?;
        output
            .as_file_mut()
            .read_exact(&mut buffer[..window_len])
            .map_err(output_error)?;
        if let Some(index) = buffer[..window_len].iter().rposition(|byte| *byte == b'\n') {
            return Ok(window_start + index as u64 + 1);
        }
        position = window_start;
    }
}

/// Offset of the first newline at or after `offset` (or end of file).
fn next_newline_offset(
    output: &mut tempfile::NamedTempFile,
    offset: u64,
    file_length: u64,
) -> Result<u64, ToolError> {
    let mut position = offset;
    let mut buffer = [0_u8; 8 * 1024];
    loop {
        if position >= file_length {
            return Ok(file_length);
        }
        output
            .as_file_mut()
            .seek(SeekFrom::Start(position))
            .map_err(output_error)?;
        let count = output
            .as_file_mut()
            .read(&mut buffer)
            .map_err(output_error)?;
        if count == 0 {
            return Ok(position);
        }
        if let Some(index) = buffer[..count].iter().position(|byte| *byte == b'\n') {
            return Ok(position + index as u64);
        }
        position += count as u64;
    }
}

// Counting newlines via `filter` is fine for command output sizes; adding a
// `memchr`/`bytecount` dependency is not worth it here.
#[allow(clippy::naive_bytecount)]
fn count_lines(file: &mut std::fs::File) -> Result<usize, ToolError> {
    file.seek(SeekFrom::Start(0)).map_err(output_error)?;
    let mut buffer = [0_u8; 8 * 1024];
    let mut newlines = 0;
    let mut last = None;
    loop {
        let count = file.read(&mut buffer).map_err(output_error)?;
        if count == 0 {
            break;
        }
        newlines += buffer[..count]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count();
        last = Some(buffer[count - 1]);
    }
    Ok(newlines + usize::from(last.is_some_and(|byte| byte != b'\n')))
}

// Counting newlines via `filter` is fine for command output sizes; adding a
// `memchr`/`bytecount` dependency is not worth it here.
#[allow(clippy::naive_bytecount)]
fn line_count(content: &[u8]) -> usize {
    if content.is_empty() {
        return 0;
    }
    content.iter().filter(|byte| **byte == b'\n').count()
        + usize::from(content.last() != Some(&b'\n'))
}

// Takes the error by value so it can be passed directly to `map_err`.
#[allow(clippy::needless_pass_by_value)]
fn output_error(error: std::io::Error) -> ToolError {
    ToolError::Execution(format!("cannot process command output: {error}"))
}

/// Convert a file-derived `u64` length to `usize`. Files too large to address
/// on a 32-bit target cannot be read into memory anyway, so reject them
/// explicitly instead of silently truncating.
fn output_length_usize(length: u64) -> Result<usize, ToolError> {
    usize::try_from(length).map_err(|_| {
        ToolError::Execution("command output is too large for this platform".to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{CancellationToken, ToolContext};
    use std::io::Write;

    fn test_context() -> ToolContext {
        test_context_with(CancellationToken::new())
    }

    fn test_context_with(cancellation: CancellationToken) -> ToolContext {
        ToolContext {
            session_id: ash_core::SessionId::new(),
            message_id: ash_core::MessageId::new(),
            part_id: ash_core::PartId::new(),
            cancellation,
            deadline: Some(std::time::Instant::now() + std::time::Duration::from_secs(30)),
        }
    }

    async fn run_in(root: &Path, command: &str, cwd: Option<&str>) -> Result<String, ToolError> {
        run_with_timeout(root, command, cwd, None).await
    }

    async fn run_with_timeout(
        root: &Path,
        command: &str,
        cwd: Option<&str>,
        timeout: Option<f64>,
    ) -> Result<String, ToolError> {
        let tool = tool(Workspace::new(root).unwrap()).unwrap();
        let mut args = serde_json::Map::new();
        args.insert("command".into(), serde_json::Value::String(command.into()));
        if let Some(cwd) = cwd {
            args.insert("cwd".into(), serde_json::Value::String(cwd.into()));
        }
        if let Some(timeout) = timeout {
            args.insert("timeout".into(), serde_json::Value::from(timeout));
        }
        let output = tool
            .execute(test_context(), serde_json::Value::Object(args))
            .await?;
        Ok(output.text)
    }

    #[tokio::test]
    async fn defaults_to_the_working_directory() {
        let root = tempfile::tempdir().unwrap();
        let expected = std::fs::canonicalize(root.path()).unwrap();

        let output = run_in(root.path(), "pwd", None).await.unwrap();

        assert!(
            output.contains(expected.to_str().unwrap()),
            "unexpected output: {output}"
        );
    }

    #[tokio::test]
    async fn preserves_stdout_and_stderr_write_order() {
        let root = tempfile::tempdir().unwrap();
        let output = run_in(
            root.path(),
            "printf 'one\\n'; printf 'two\\n' >&2; printf 'three\\n'",
            None,
        )
        .await
        .unwrap();

        assert_eq!(output, "one\ntwo\nthree\n");
    }

    #[tokio::test]
    async fn runs_in_the_requested_cwd() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("src")).unwrap();

        let output = run_in(root.path(), "pwd", Some("src")).await.unwrap();

        assert!(output.contains("src"), "unexpected output: {output}");
    }

    #[tokio::test]
    async fn resolves_absolute_cwd_within_working_dir() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("src")).unwrap();

        let output = run_in(
            root.path(),
            "pwd",
            Some(root.path().join("src").to_str().unwrap()),
        )
        .await
        .unwrap();

        assert!(output.contains("src"), "unexpected output: {output}");
    }

    #[tokio::test]
    async fn allows_cwd_outside_working_dir() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let expected = std::fs::canonicalize(outside.path()).unwrap();

        let output = run_in(root.path(), "pwd", Some(outside.path().to_str().unwrap()))
            .await
            .unwrap();

        assert_eq!(output.trim(), expected.to_str().unwrap());
    }

    #[tokio::test]
    async fn allows_cwd_escaping_via_parent() {
        let root = tempfile::tempdir().unwrap();
        let sub = root.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let expected = std::fs::canonicalize(root.path()).unwrap();

        let output = run_in(&sub, "pwd", Some("..")).await.unwrap();

        assert_eq!(output.trim(), expected.to_str().unwrap());
    }

    #[tokio::test]
    async fn rejects_cwd_that_is_not_a_directory() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("file.txt"), "x").unwrap();

        let error = run_in(root.path(), "pwd", Some("file.txt"))
            .await
            .unwrap_err();

        assert!(error.to_string().contains("not a directory"));
    }

    #[tokio::test]
    async fn reports_nonzero_exit_as_a_typed_error() {
        let root = tempfile::tempdir().unwrap();

        let error = run_in(root.path(), "printf failure >&2; exit 7", None)
            .await
            .unwrap_err();

        assert!(matches!(
            error,
            ToolError::CommandFailed { status, output }
                if status == "7" && output.contains("failure")
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn allows_cwd_symlink_that_resolves_outside_working_dir() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("outside")).unwrap();
        let expected = std::fs::canonicalize(outside.path()).unwrap();

        let output = run_in(root.path(), "pwd", Some("outside")).await.unwrap();

        assert_eq!(output.trim(), expected.to_str().unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn allows_cwd_symlink_that_resolves_inside_working_dir() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("src")).unwrap();
        std::os::unix::fs::symlink("src", root.path().join("source")).unwrap();
        let expected = std::fs::canonicalize(root.path().join("src")).unwrap();

        let output = run_in(root.path(), "pwd", Some("source")).await.unwrap();

        assert_eq!(output.trim(), expected.to_str().unwrap());
    }

    #[test]
    fn rejects_invalid_timeouts() {
        assert!(crate::timeout::parse_positive_seconds(0.0).is_err());
        assert!(crate::timeout::parse_positive_seconds(f64::INFINITY).is_err());
        assert_eq!(
            crate::timeout::parse_positive_seconds(0.5).unwrap(),
            Duration::from_millis(500)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_terminates_background_descendants() {
        let root = tempfile::tempdir().unwrap();
        let error = run_with_timeout(
            root.path(),
            "(sleep 0.2; printf survived > descendant) & wait",
            None,
            Some(0.05),
        )
        .await
        .unwrap_err();

        assert!(error.to_string().contains("timeout"));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!root.path().join("descendant").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_execution_terminates_background_descendants() {
        let root = tempfile::tempdir().unwrap();
        let tool = tool(Workspace::new(root.path()).unwrap()).unwrap();
        let task = tokio::spawn(async move {
            tool.execute(
                test_context(),
                serde_json::json!({
                    "command": "printf started > started; (sleep 0.2; printf survived > descendant) & wait"
                }),
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(1), async {
            while !root.path().join("started").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        task.abort();
        let _ = task.await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!root.path().join("descendant").exists());
    }

    #[tokio::test]
    async fn cancelled_execution_terminates_the_command() {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().to_path_buf();
        let tool = tool(Workspace::new(&root_path).unwrap()).unwrap();
        let cancellation = CancellationToken::new();
        let task_cancellation = cancellation.clone();
        let spawned = tokio::spawn(async move {
            let ctx = test_context_with(task_cancellation);
            tool.execute(
                ctx,
                serde_json::json!({ "command": "printf started > started; sleep 30" }),
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(1), async {
            while !root_path.join("started").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        cancellation.cancel();

        let error = spawned.await.unwrap().unwrap_err();
        assert!(matches!(error, ToolError::Cancelled));
    }

    #[test]
    fn saves_full_output_when_truncated() {
        let output = (0..=DEFAULT_MAX_LINES)
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(output.as_bytes()).unwrap();
        let rendered = render_output(file).unwrap();

        assert!(rendered.contains("Full output:"));
        assert!(!rendered.starts_with("0\n"));
        let path = rendered
            .rsplit_once("Full output: ")
            .map(|(_, path)| path.trim_end_matches(']'))
            .unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn renders_a_bounded_tail_for_very_large_output() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        for _ in 0..1024 {
            file.write_all(&[b'x'; 8 * 1024]).unwrap();
        }

        let rendered = render_output(file).unwrap();

        assert!(rendered.len() < DEFAULT_MAX_BYTES + 512);
        let path = rendered
            .rsplit_once("Full output: ")
            .map(|(_, path)| path.trim_end_matches(']'))
            .unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn keeps_a_complete_line_when_the_byte_window_starts_on_a_boundary() {
        let line = format!("{}\n", "a".repeat(DEFAULT_MAX_BYTES - 1));
        assert_eq!(line.len(), DEFAULT_MAX_BYTES);
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"head\n").unwrap();
        file.write_all(line.as_bytes()).unwrap();

        let rendered = render_output(file).unwrap();

        assert!(rendered.starts_with('a'), "{rendered}");
        assert!(!rendered.contains("oversized line"), "{rendered}");
        let path = rendered
            .rsplit_once("Full output: ")
            .map(|(_, path)| path.trim_end_matches(']'))
            .unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn drops_only_the_partial_first_line_of_a_byte_window() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"xxxxDROP_ME\nKEEP_THIS\n").unwrap();
        let padding = DEFAULT_MAX_BYTES + 7 - "xxxxDROP_ME\nKEEP_THIS\n".len();
        file.write_all(&vec![b'p'; padding]).unwrap();

        let rendered = render_output(file).unwrap();

        assert!(rendered.contains("KEEP_THIS"), "{rendered}");
        assert!(!rendered.contains("DROP_ME"), "{rendered}");
        let path = rendered
            .rsplit_once("Full output: ")
            .map(|(_, path)| path.trim_end_matches(']'))
            .unwrap();
        std::fs::remove_file(path).unwrap();
    }
}
