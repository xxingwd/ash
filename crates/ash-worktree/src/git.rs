use ash_core::{AppError, AshError};
use std::{
    ffi::OsStr,
    path::{Component, Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};
use tokio::process::Command;

const GIT_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) async fn create(
    project: &Path,
    directory: &Path,
    branch: &str,
    base: Option<&str>,
) -> Result<(), AshError> {
    validate_branch(branch)?;
    let project = canonical_project_root(project).await?;
    let directory = prepare_new_directory(&project, directory).await?;
    ensure_branch_absent(&project, branch).await?;
    let commit = base_commit(&project, base).await?;
    let mut command = git_command(&project);
    command
        .args(["worktree", "add", "-b", branch])
        .arg(&directory)
        .arg(commit);
    let output = run_process(command, "git worktree add", GIT_TIMEOUT).await?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = stderr_text(&output);
    if stderr.contains("already exists") || stderr.contains("already checked out") {
        return Err(AshError::App(AppError::Conflict));
    }
    Err(git_failure("git worktree add", &output))
}

pub(super) async fn list(project: &Path) -> Result<Vec<(PathBuf, String)>, AshError> {
    let project = canonical_project_root(project).await?;
    let output = run_git(&project, &["worktree", "list", "--porcelain", "-z"]).await?;
    if !output.status.success() {
        return Err(git_failure("git worktree list", &output));
    }
    Ok(parse_worktrees(&project, &output.stdout))
}

// In porcelain -z, an empty field terminates each worktree record.
fn parse_worktrees(project: &Path, output: &[u8]) -> Vec<(PathBuf, String)> {
    let mut result = Vec::new();
    let mut path = None;
    let mut branch = None;
    for field in output.split(|byte| *byte == 0) {
        if let Some(value) = field.strip_prefix(b"worktree ") {
            path = std::str::from_utf8(value).ok().map(PathBuf::from);
        } else if let Some(value) = field.strip_prefix(b"branch refs/heads/") {
            branch = std::str::from_utf8(value).ok().map(str::to_owned);
        } else if field.starts_with(b"prunable") || field.starts_with(b"locked") {
            path = None;
        } else if field.is_empty() {
            if let (Some(directory), Some(name)) = (path.take(), branch.take()) {
                if directory != project {
                    result.push((directory, name));
                }
            }
        }
    }
    result
}

pub(super) async fn remove(project: &Path, directory: &Path, branch: &str) -> Result<(), AshError> {
    verify(project, directory, branch).await?;
    if directory == project
        || !tokio::fs::symlink_metadata(directory.join(".git"))
            .await?
            .is_file()
    {
        return Err(invalid("只能移除独立工作树"));
    }
    // Git may remove ignored files even without --force. Keep local credentials and build outputs safe.
    let status = run_git(
        directory,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=normal",
            "--ignored=matching",
            "--ignore-submodules=none",
        ],
    )
    .await?;
    if !status.status.success() {
        return Err(git_failure("git status", &status));
    }
    if !status.stdout.is_empty() {
        return Err(invalid(
            "工作树含未提交、未跟踪或被忽略的文件，请先检查并保存。",
        ));
    }
    let mut command = git_command(project);
    command.args(["worktree", "remove", "--"]).arg(directory);
    let result = run_process(command, "git worktree remove", GIT_TIMEOUT).await?;
    if !result.status.success() {
        return Err(git_failure("git worktree remove", &result));
    }
    Ok(())
}

pub(super) async fn verify(project: &Path, directory: &Path, branch: &str) -> Result<(), AshError> {
    validate_branch(branch)?;
    let project = canonical_project_root(project).await?;
    if !tokio::fs::try_exists(directory).await? {
        return Err(invalid(format!("工作树目录不存在。请用 git worktree list 核对，并将分支「{branch}」的工作树恢复到 {} 后重试。",directory.display())));
    }
    let directory = canonical_existing_directory(&project, directory).await?;
    let project_common = git_common_dir(&project).await?;
    let directory_common = git_common_dir(&directory).await?;
    if project_common != directory_common {
        return Err(invalid(
            "worktree directory belongs to a different Git repository",
        ));
    }
    let top = git_toplevel(&directory).await?;
    if top != directory {
        return Err(invalid(
            "worktree directory must be the root of its Git worktree",
        ));
    }
    let current = git_current_branch(&directory).await?;
    if current != branch {
        return Err(invalid(format!(
            "工作树已切到「{current}」。请先保存改动，切回「{branch}」后重试。"
        )));
    }
    Ok(())
}

async fn canonical_project_root(project: &Path) -> Result<PathBuf, AshError> {
    validate_absolute_path(project, "project")?;
    let canonical = tokio::fs::canonicalize(project).await.map_err(|error| {
        invalid(format!(
            "cannot resolve project directory {}: {error}",
            project.display()
        ))
    })?;
    let metadata = tokio::fs::metadata(&canonical).await.map_err(|error| {
        invalid(format!(
            "cannot inspect project directory {}: {error}",
            canonical.display()
        ))
    })?;
    if !metadata.is_dir() {
        return Err(invalid("project must be a directory"));
    }
    let top = git_toplevel(&canonical).await?;
    if top != canonical {
        return Err(invalid(
            "project must be the Git repository root, not a subdirectory",
        ));
    }
    Ok(canonical)
}

async fn prepare_new_directory(project: &Path, directory: &Path) -> Result<PathBuf, AshError> {
    validate_absolute_path(directory, "worktree directory")?;
    if has_git_component(directory) {
        return Err(invalid(
            "worktree directory must not be inside Git metadata",
        ));
    }
    let file_name = directory
        .file_name()
        .ok_or_else(|| invalid("worktree directory must have a name"))?;
    let parent = directory
        .parent()
        .ok_or_else(|| invalid("worktree directory must have a parent"))?;
    let parent_metadata = tokio::fs::metadata(parent).await.map_err(|error| {
        invalid(format!(
            "worktree parent {} is unavailable: {error}",
            parent.display()
        ))
    })?;
    if !parent_metadata.is_dir() {
        return Err(invalid("worktree parent must be a directory"));
    }
    let canonical_parent = tokio::fs::canonicalize(parent).await.map_err(|error| {
        invalid(format!(
            "cannot resolve worktree parent {}: {error}",
            parent.display()
        ))
    })?;
    if canonical_parent != parent {
        return Err(invalid(
            "worktree parent must not redirect through symlinks",
        ));
    }
    let target = canonical_parent.join(file_name);
    if target == project {
        return Err(AshError::App(AppError::Conflict));
    }
    if target.starts_with(project.join(".git")) {
        return Err(invalid(
            "worktree directory must not be inside Git metadata",
        ));
    }
    if has_git_component(&target) {
        return Err(invalid(
            "worktree directory must not be inside Git metadata",
        ));
    }
    if tokio::fs::canonicalize(project.join(".git"))
        .await
        .ok()
        .is_some_and(|git_dir| target.starts_with(git_dir))
    {
        return Err(invalid(
            "worktree directory must not be inside Git metadata",
        ));
    }
    match tokio::fs::symlink_metadata(&target).await {
        Ok(_) => return Err(AshError::App(AppError::Conflict)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(invalid(format!(
                "cannot inspect worktree directory {}: {error}",
                target.display()
            )));
        }
    }
    Ok(target)
}

async fn canonical_existing_directory(
    project: &Path,
    directory: &Path,
) -> Result<PathBuf, AshError> {
    validate_absolute_path(directory, "worktree directory")?;
    if has_git_component(directory) {
        return Err(invalid(
            "worktree directory must not be inside Git metadata",
        ));
    }
    let metadata = tokio::fs::symlink_metadata(directory)
        .await
        .map_err(|error| {
            invalid(format!(
                "cannot inspect worktree directory {}: {error}",
                directory.display()
            ))
        })?;
    if metadata.file_type().is_symlink() {
        return Err(invalid("worktree directory must not be a symlink"));
    }
    if !metadata.is_dir() {
        return Err(invalid("worktree directory must be a directory"));
    }
    let canonical = tokio::fs::canonicalize(directory).await.map_err(|error| {
        invalid(format!(
            "cannot resolve worktree directory {}: {error}",
            directory.display()
        ))
    })?;
    if canonical != directory {
        return Err(invalid(
            "worktree directory must not redirect through symlinks",
        ));
    }
    if has_git_component(&canonical) {
        return Err(invalid(
            "worktree directory must not be inside Git metadata",
        ));
    }
    if tokio::fs::canonicalize(project.join(".git"))
        .await
        .ok()
        .is_some_and(|git_dir| canonical.starts_with(git_dir))
    {
        return Err(invalid(
            "worktree directory must not be inside Git metadata",
        ));
    }
    Ok(canonical)
}

fn validate_absolute_path(path: &Path, label: &str) -> Result<(), AshError> {
    let text = path
        .to_str()
        .ok_or_else(|| invalid(format!("{label} must be valid UTF-8")))?;
    if !path.is_absolute() {
        return Err(invalid(format!("{label} must be an absolute path")));
    }
    if text.contains('\0') || text.chars().any(char::is_control) {
        return Err(invalid(format!(
            "{label} must not contain control characters"
        )));
    }
    if text
        .split(std::path::is_separator)
        .any(|part| part == "." || part == "..")
    {
        return Err(invalid(format!(
            "{label} must not contain '.' or '..' path components"
        )));
    }
    if path.file_name().is_none() {
        return Err(invalid(format!("{label} must name a directory")));
    }
    Ok(())
}

fn has_git_component(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::Normal(name) if name == OsStr::new(".git")))
}

fn validate_branch(branch: &str) -> Result<(), AshError> {
    if branch.is_empty() || branch == "HEAD" || branch == "@" || branch.starts_with('-') {
        return Err(invalid("invalid Git branch name"));
    }
    if branch.starts_with('/')
        || branch.ends_with('/')
        || branch.ends_with('.')
        || branch.contains("//")
        || branch.contains("..")
        || branch.contains("@{")
        || branch.contains('\\')
    {
        return Err(invalid("invalid Git branch name"));
    }
    if branch.chars().any(|ch| {
        ch.is_control() || ch.is_whitespace() || matches!(ch, '~' | '^' | ':' | '?' | '*' | '[')
    }) {
        return Err(invalid("invalid Git branch name"));
    }
    if branch.split('/').any(|component| {
        component.is_empty()
            || component.starts_with('.')
            || component.to_ascii_lowercase().ends_with(".lock")
    }) {
        return Err(invalid("invalid Git branch name"));
    }
    Ok(())
}

async fn ensure_branch_absent(project: &Path, branch: &str) -> Result<(), AshError> {
    let refname = format!("refs/heads/{branch}");
    let output = run_git(project, &["show-ref", "--verify", "--quiet", &refname]).await?;
    match output.status.code() {
        Some(0) => Err(AshError::App(AppError::Conflict)),
        Some(1) => Ok(()),
        _ => Err(git_failure("git show-ref", &output)),
    }
}

async fn base_commit(project: &Path, base: Option<&str>) -> Result<String, AshError> {
    if let Some(reference) = base {
        if !(reference.starts_with("refs/heads/") || reference.starts_with("refs/remotes/")) {
            return Err(invalid("基准分支必须是本地分支或远端跟踪分支"));
        }
    }
    // Resolve the exact ref once. A tag with the same short name must never be used.
    let reference = base.unwrap_or("HEAD");
    let output = run_git(project, &["show-ref", "--verify", "--hash", reference]).await?;
    if !output.status.success() {
        return Err(invalid(format!("无法读取基准分支 {reference}，请重新选择")));
    }
    let hash = std::str::from_utf8(&output.stdout).map_err(|_| invalid("invalid Git object id"))?;
    Ok(hash.trim_end().to_owned())
}

async fn git_toplevel(base: &Path) -> Result<PathBuf, AshError> {
    let output = run_git(base, &["rev-parse", "--show-toplevel"]).await?;
    if !output.status.success() {
        return Err(git_failure("git rev-parse --show-toplevel", &output));
    }
    let path = parse_git_path(base, &output.stdout, "git rev-parse --show-toplevel")?;
    tokio::fs::canonicalize(&path).await.map_err(|error| {
        invalid(format!(
            "cannot resolve Git root {}: {error}",
            path.display()
        ))
    })
}

async fn git_common_dir(base: &Path) -> Result<PathBuf, AshError> {
    let output = run_git(base, &["rev-parse", "--git-common-dir"]).await?;
    if !output.status.success() {
        return Err(git_failure("git rev-parse --git-common-dir", &output));
    }
    let path = parse_git_path(base, &output.stdout, "git rev-parse --git-common-dir")?;
    tokio::fs::canonicalize(&path).await.map_err(|error| {
        invalid(format!(
            "cannot resolve Git common directory {}: {error}",
            path.display()
        ))
    })
}

async fn git_current_branch(directory: &Path) -> Result<String, AshError> {
    let output = run_git(directory, &["symbolic-ref", "--quiet", "HEAD"]).await?;
    if !output.status.success() {
        return Err(invalid(
            "工作树处于分离状态，请先保存改动，再切回会话分支。",
        ));
    }
    let text = std::str::from_utf8(&output.stdout)
        .map_err(|_| invalid("Git returned a non-UTF-8 branch name"))?;
    let branch = text
        .trim_end_matches(['\n', '\r'])
        .strip_prefix("refs/heads/")
        .filter(|branch| !branch.is_empty())
        .ok_or_else(|| invalid("工作树处于分离状态，请先保存改动，再切回会话分支。"))?;
    Ok(branch.to_owned())
}

fn parse_git_path(base: &Path, bytes: &[u8], label: &str) -> Result<PathBuf, AshError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| invalid(format!("{label} returned a non-UTF-8 path")))?;
    let text = text.trim_end_matches(['\n', '\r']);
    if text.is_empty() {
        return Err(invalid(format!("{label} returned an empty path")));
    }
    let path = PathBuf::from(text);
    Ok(if path.is_absolute() {
        path
    } else {
        base.join(path)
    })
}

async fn run_git(cwd: &Path, args: &[&str]) -> Result<Output, AshError> {
    let mut command = git_command(cwd);
    command.args(args);
    run_process(command, "git", GIT_TIMEOUT).await
}

fn git_command(cwd: &Path) -> Command {
    let mut command = ash_core::background_command("git");
    command
        .current_dir(cwd)
        .arg("--no-pager")
        .arg("-c")
        .arg(format!("core.hooksPath={}", null_device()))
        .args(["-c", "core.fsmonitor=false"])
        .args(["-c", "core.untrackedCache=false"])
        .arg("-c")
        .arg(format!("core.attributesFile={}", null_device()))
        .args(["-c", "color.ui=false"])
        .args(["-c", "advice.detachedHead=false"])
        .env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_SYSTEM", null_device())
        .env("GIT_CONFIG_GLOBAL", null_device())
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_PAGER", "cat")
        .env("LC_ALL", "C")
        .env("LANG", "C");
    command
}

fn null_device() -> &'static str {
    if cfg!(windows) {
        "NUL"
    } else {
        "/dev/null"
    }
}

async fn run_process(
    mut command: Command,
    label: &str,
    timeout: Duration,
) -> Result<Output, AshError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    let child = command
        .spawn()
        .map_err(|error| invalid(format!("failed to start {label}: {error}")))?;
    #[cfg(unix)]
    let mut group = ProcessGroup::new(child.id());
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(output)) => {
            #[cfg(unix)]
            group.disarm();
            Ok(output)
        }
        Ok(Err(error)) => Err(invalid(format!("{label} failed: {error}"))),
        Err(_) => Err(invalid(format!("{label} timed out after {timeout:?}"))),
    }
}

#[cfg(unix)]
struct ProcessGroup {
    pid: Option<u32>,
}

#[cfg(unix)]
impl ProcessGroup {
    fn new(pid: Option<u32>) -> Self {
        Self { pid }
    }

    fn disarm(&mut self) {
        self.pid = None;
    }
}

#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        let Some(pid) = self.pid.take() else {
            return;
        };
        let Ok(pid) = i32::try_from(pid) else {
            return;
        };
        if pid <= 0 {
            return;
        }
        // The child was started as its own process-group leader, so killing
        // the group also terminates any descendants on timeout or cancellation.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
}

fn git_failure(label: &str, output: &Output) -> AshError {
    let stderr = stderr_text(output);
    if stderr.is_empty() {
        invalid(format!("{label} exited with {}", output.status))
    } else {
        let detail: String = stderr.chars().take(2048).collect();
        invalid(format!("{label} failed: {detail}"))
    }
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_owned()
}

fn invalid(message: impl Into<String>) -> AshError {
    AshError::Config(message.into().into())
}

#[test]
fn lists_only_attached_unlocked_worktrees_outside_the_project_checkout() {
    let output = b"worktree /project\0branch refs/heads/main\0\0\
                   worktree /locked\0branch refs/heads/wip\0locked in use\0\0\
                   worktree /detached\0HEAD abc\0detached\0\0\
                   worktree /gone\0branch refs/heads/old\0prunable missing\0\0\
                   worktree /with space\nand newline\0HEAD def\0branch refs/heads/feat/new\0\0";
    assert_eq!(
        parse_worktrees(Path::new("/project"), output),
        vec![(PathBuf::from("/with space\nand newline"), "feat/new".into())]
    );
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    async fn wait_until_dead(pid: i32) {
        for _ in 0..200 {
            if unsafe { libc::kill(pid, 0) } != 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("process {pid} is still alive");
    }

    fn spawn_sleepers(dir: &Path) -> Command {
        let mut command = ash_core::background_command("sh");
        command
            .arg("-c")
            .arg("echo $$ > \"$1\"; sleep 30 & echo $! > \"$2\"; wait")
            .arg("sh")
            .arg(dir.join("parent.pid"))
            .arg(dir.join("child.pid"));
        command
    }

    async fn pids(dir: &Path) -> (i32, i32) {
        let parent = std::fs::read_to_string(dir.join("parent.pid")).unwrap();
        let child = std::fs::read_to_string(dir.join("child.pid")).unwrap();
        (
            parent.trim().parse().unwrap(),
            child.trim().parse().unwrap(),
        )
    }

    async fn wait_for_pids(dir: &Path) {
        for _ in 0..200 {
            if dir.join("parent.pid").exists() && dir.join("child.pid").exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("process did not record its pids");
    }

    #[tokio::test]
    async fn timeout_kills_process_group() {
        let temp = tempfile::tempdir().unwrap();
        let error = run_process(
            spawn_sleepers(temp.path()),
            "test process",
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("timed out"));
        wait_for_pids(temp.path()).await;
        let (parent, child) = pids(temp.path()).await;
        wait_until_dead(parent).await;
        wait_until_dead(child).await;
    }

    #[tokio::test]
    async fn dropping_future_kills_process_group() {
        let temp = tempfile::tempdir().unwrap();
        let task = tokio::spawn(run_process(
            spawn_sleepers(temp.path()),
            "test process",
            Duration::from_secs(60),
        ));
        wait_for_pids(temp.path()).await;
        let (parent, child) = pids(temp.path()).await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        wait_until_dead(parent).await;
        wait_until_dead(child).await;
    }
}
