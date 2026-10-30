//! Private index and object directory. Never writes the user's index, objects, refs, or work tree.

use super::{
    path, FileChangeStats, FileChangeStatus, SnapshotError, StoredFileChange, GIT_OUTPUT_LIMIT,
    GIT_TIMEOUT, PATCH_LIMIT,
};
use ash_core::CancellationToken;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};

#[derive(Debug)]
pub(super) struct GitBaseline {
    git: PrivateGit,
    tree: String,
}

#[derive(Debug)]
struct PrivateGit {
    toplevel: PathBuf,
    prefix: String,
    index: PathBuf,
    object_directory: PathBuf,
    alternate_objects: PathBuf,
}

impl PrivateGit {
    fn pathspec(&self) -> &str {
        if self.prefix.is_empty() {
            "."
        } else {
            &self.prefix
        }
    }
}

pub(super) struct SnapshotDiff {
    pub changes: Vec<StoredFileChange>,
    pub covered: BTreeSet<String>,
}

pub(super) struct GitRoot {
    toplevel: PathBuf,
    repo_objects: PathBuf,
    prefix: String,
}

struct NumstatRow {
    counts: FileChangeStats,
    path: String,
    previous: Option<String>,
}

struct NamedStatus {
    status: FileChangeStatus,
    previous: Option<String>,
}

struct NulCursor<'a> {
    rest: &'a [u8],
}

impl<'a> NulCursor<'a> {
    fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }

    fn next_field(&mut self) -> Result<&'a str, SnapshotError> {
        let end = self
            .rest
            .iter()
            .position(|byte| *byte == 0)
            .ok_or_else(|| SnapshotError::Failed("truncated git record".into()))?;
        let text = std::str::from_utf8(&self.rest[..end])
            .map_err(|_| SnapshotError::Failed("git path is not utf-8".into()))?;
        self.rest = &self.rest[end + 1..];
        Ok(text)
    }
}

pub(super) async fn find_repository(
    project: &Path,
    shutdown: &CancellationToken,
) -> Result<Option<GitRoot>, SnapshotError> {
    let Some(toplevel) = rev_parse(project, &["rev-parse", "--show-toplevel"], shutdown).await?
    else {
        return Ok(None);
    };
    let Some(objects) =
        rev_parse(project, &["rev-parse", "--git-path", "objects"], shutdown).await?
    else {
        return Ok(None);
    };
    GitRoot::resolve(project, &toplevel, &objects).map(Some)
}

async fn rev_parse(
    project: &Path,
    args: &[&str],
    shutdown: &CancellationToken,
) -> Result<Option<String>, SnapshotError> {
    match git_text(project, args, shutdown).await {
        Ok(text) => Ok(Some(text)),
        Err(SnapshotError::RepositoryUnavailable) => Ok(None),
        Err(error) => Err(error),
    }
}

impl GitRoot {
    fn resolve(project: &Path, toplevel: &str, objects: &str) -> Result<Self, SnapshotError> {
        let toplevel = PathBuf::from(toplevel.trim());
        // Git may print a path that cannot be canonicalized, such as a missing work tree.
        let toplevel = std::fs::canonicalize(&toplevel).unwrap_or(toplevel);
        let objects = PathBuf::from(objects.trim());
        let objects = if objects.is_absolute() {
            objects
        } else {
            project.join(objects)
        };
        let repo_objects = std::fs::canonicalize(&objects).unwrap_or(objects);
        let prefix = project
            .strip_prefix(&toplevel)
            .map(path::components)
            .map_err(|_| SnapshotError::Failed("project is outside its git work tree".into()))?;
        Ok(Self {
            toplevel,
            repo_objects,
            prefix,
        })
    }
}

pub(super) async fn write_baseline(
    temp: &Path,
    root: GitRoot,
    shutdown: &CancellationToken,
) -> Result<GitBaseline, SnapshotError> {
    let object_directory = temp.join("objects");
    std::fs::create_dir_all(object_directory.join("info"))?;
    std::fs::write(
        object_directory.join("info/alternates"),
        format!("{}\n", root.repo_objects.display()),
    )?;
    let git = PrivateGit {
        toplevel: root.toplevel,
        prefix: root.prefix,
        index: temp.join("index"),
        object_directory,
        alternate_objects: root.repo_objects,
    };
    let tree = write_tree(&git, shutdown).await?;
    Ok(GitBaseline { git, tree })
}

pub(super) async fn diff_baseline(
    baseline: &GitBaseline,
    shutdown: &CancellationToken,
) -> Result<SnapshotDiff, SnapshotError> {
    let end = write_tree(&baseline.git, shutdown).await?;
    let git = &baseline.git;
    let coverage = tree_coverage(git, &baseline.tree, &end, shutdown).await?;
    let numstat = run_git(
        &git.toplevel,
        &[
            "diff-tree",
            "-r",
            "-M",
            "-z",
            "--numstat",
            &baseline.tree,
            &end,
        ],
        Some(git),
        shutdown,
        GIT_OUTPUT_LIMIT,
        GIT_TIMEOUT,
    )
    .await?;
    let status = run_git(
        &git.toplevel,
        &[
            "diff-tree",
            "-r",
            "-M",
            "-z",
            "--name-status",
            &baseline.tree,
            &end,
        ],
        Some(git),
        shutdown,
        GIT_OUTPUT_LIMIT,
        GIT_TIMEOUT,
    )
    .await?;
    let pending = parsed_changes(&numstat, &status, &git.prefix, &git.toplevel)?;
    let mut changes = Vec::with_capacity(pending.len());
    for (repo_path, previous_repo_path, mut change) in pending {
        if matches!(change.summary.stats, FileChangeStats::Lines { .. }) {
            change.patch = text_patch(
                git,
                &baseline.tree,
                &end,
                &repo_path,
                previous_repo_path.as_deref(),
                shutdown,
            )
            .await?;
        }
        changes.push(change);
    }
    Ok(SnapshotDiff {
        changes,
        covered: coverage,
    })
}

pub(super) async fn target_coverage(
    baseline: &GitBaseline,
    target: &Path,
    shutdown: &CancellationToken,
) -> Result<Option<String>, SnapshotError> {
    let Ok(repo_path) = target.strip_prefix(&baseline.git.toplevel) else {
        return Ok(None);
    };
    let repo_path = path::components(repo_path);
    let Some(display) = path::project_relative(&baseline.git.prefix, &repo_path) else {
        return Ok(None);
    };
    if display.is_empty() {
        return Ok(None);
    }
    let ignored = run_git(
        &baseline.git.toplevel,
        &["check-ignore", "--no-index", "--", &repo_path],
        Some(&baseline.git),
        shutdown,
        GIT_OUTPUT_LIMIT,
        GIT_TIMEOUT,
    )
    .await?;
    Ok(ignored.is_empty().then_some(display))
}

async fn tree_coverage(
    git: &PrivateGit,
    baseline: &str,
    end: &str,
    shutdown: &CancellationToken,
) -> Result<BTreeSet<String>, SnapshotError> {
    let mut covered = BTreeSet::new();
    for tree in [baseline, end] {
        let bytes = run_git(
            &git.toplevel,
            &["ls-tree", "-r", "-z", "--name-only", tree],
            Some(git),
            shutdown,
            GIT_OUTPUT_LIMIT,
            GIT_TIMEOUT,
        )
        .await?;
        let mut cursor = NulCursor { rest: &bytes };
        while !cursor.is_empty() {
            let repo_path = cursor.next_field()?;
            if let Some(path) = path::project_relative(&git.prefix, repo_path) {
                covered.insert(path);
            }
        }
    }
    Ok(covered)
}

async fn write_tree(
    git: &PrivateGit,
    shutdown: &CancellationToken,
) -> Result<String, SnapshotError> {
    let pathspec = git.pathspec();
    run_git(
        &git.toplevel,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "add",
            "-A",
            "--",
            pathspec,
        ],
        Some(git),
        shutdown,
        GIT_OUTPUT_LIMIT,
        GIT_TIMEOUT,
    )
    .await?;
    let tree = run_git(
        &git.toplevel,
        &["write-tree"],
        Some(git),
        shutdown,
        GIT_OUTPUT_LIMIT,
        GIT_TIMEOUT,
    )
    .await?;
    let tree = String::from_utf8(tree)
        .map_err(|_| SnapshotError::Failed("git output is not utf-8".into()))?;
    Ok(tree.trim().to_string())
}

async fn text_patch(
    git: &PrivateGit,
    baseline: &str,
    end: &str,
    path: &str,
    previous_path: Option<&str>,
    shutdown: &CancellationToken,
) -> Result<Option<String>, SnapshotError> {
    let mut args = vec![
        "diff-tree",
        "-p",
        "--no-ext-diff",
        "--no-textconv",
        "-U3",
        "-M",
        baseline,
        end,
        "--",
    ];
    if let Some(previous_path) = previous_path {
        args.push(previous_path);
    }
    args.push(path);
    let bytes = match run_git(
        &git.toplevel,
        &args,
        Some(git),
        shutdown,
        PATCH_LIMIT,
        GIT_TIMEOUT,
    )
    .await
    {
        Ok(bytes) => bytes,
        Err(SnapshotError::OutputExceeded) => return Ok(None),
        Err(error) => return Err(error),
    };
    let patch = String::from_utf8_lossy(&bytes).into_owned();
    Ok((!patch.is_empty() && patch.len() <= PATCH_LIMIT).then_some(patch))
}

async fn git_text(
    cwd: &Path,
    args: &[&str],
    shutdown: &CancellationToken,
) -> Result<String, SnapshotError> {
    let bytes = run_git(cwd, args, None, shutdown, GIT_OUTPUT_LIMIT, GIT_TIMEOUT).await?;
    String::from_utf8(bytes).map_err(|_| SnapshotError::Failed("git output is not utf-8".into()))
}

fn git_command(cwd: &Path, args: &[&str], private: Option<&PrivateGit>) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_ASKPASS", "true")
        .env("GCM_INTERACTIVE", "never")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(private) = private {
        command
            .env("GIT_INDEX_FILE", &private.index)
            .env("GIT_OBJECT_DIRECTORY", &private.object_directory)
            .env(
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                &private.alternate_objects,
            );
    }
    command
}

fn spawn_git(
    cwd: &Path,
    args: &[&str],
    private: Option<&PrivateGit>,
) -> Result<tokio::process::Child, SnapshotError> {
    match git_command(cwd, args, private).spawn() {
        Ok(child) => Ok(child),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(SnapshotError::RepositoryUnavailable)
        }
        Err(error) => Err(error.into()),
    }
}

async fn read_limited(
    stdout: tokio::process::ChildStdout,
    limit: usize,
) -> Result<Vec<u8>, SnapshotError> {
    let mut bytes = Vec::new();
    stdout
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > limit {
        return Err(SnapshotError::OutputExceeded);
    }
    Ok(bytes)
}

async fn read_stderr(mut stderr: tokio::process::ChildStderr) -> Result<Vec<u8>, SnapshotError> {
    let mut detail = Vec::new();
    (&mut stderr).take(1024).read_to_end(&mut detail).await?;
    // Retain only the diagnostic prefix, but drain the pipe so Git cannot block on it.
    tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await?;
    Ok(detail)
}

async fn run_git(
    cwd: &Path,
    args: &[&str],
    private: Option<&PrivateGit>,
    shutdown: &CancellationToken,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<u8>, SnapshotError> {
    if shutdown.is_cancelled() {
        return Err(SnapshotError::Failed("shutdown".into()));
    }
    let mut child = spawn_git(cwd, args, private)?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| SnapshotError::Failed("git has no stdout".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| SnapshotError::Failed("git has no stderr".into()))?;
    let result = tokio::select! {
        biased;
        _ = shutdown.cancelled() => Err(SnapshotError::Failed("shutdown".into())),
        _ = tokio::time::sleep(timeout) => Err(SnapshotError::Failed("git command timed out".into())),
        result = async {
            let (status, bytes, detail) = tokio::try_join!(
                async { child.wait().await.map_err(SnapshotError::from) },
                read_limited(stdout, limit),
                read_stderr(stderr),
            )?;
            if status.success() {
                Ok(bytes)
            } else if args.first() == Some(&"rev-parse") {
                Err(SnapshotError::RepositoryUnavailable)
            } else if args.first() == Some(&"check-ignore") && status.code() == Some(1) {
                // `check-ignore` uses exit code 1 to mean that no ignore rule matched.
                Ok(bytes)
            } else {
                Err(SnapshotError::Failed(format!(
                    "git {} failed: {}",
                    args.first().copied().unwrap_or("command"),
                    String::from_utf8_lossy(&detail),
                )))
            }
        } => result,
    };
    if result.is_err() {
        let _ = child.kill().await;
    }
    result
}

fn parsed_changes(
    numstat: &[u8],
    status: &[u8],
    prefix: &str,
    toplevel: &Path,
) -> Result<Vec<(String, Option<String>, StoredFileChange)>, SnapshotError> {
    let rows = parse_numstat(numstat)?;
    let names = parse_name_status(status)?;
    Ok(rows
        .into_iter()
        .filter_map(|row| change_inside_project(row, &names, prefix, toplevel))
        .collect())
}

fn change_inside_project(
    row: NumstatRow,
    names: &BTreeMap<String, NamedStatus>,
    prefix: &str,
    toplevel: &Path,
) -> Option<(String, Option<String>, StoredFileChange)> {
    let path = path::project_relative(prefix, &row.path)?;
    let named = names.get(&row.path);
    let previous_repo_path = row
        .previous
        .clone()
        .or_else(|| names.get(&row.path).and_then(|name| name.previous.clone()));
    let previous = previous_repo_path
        .as_deref()
        .map(|old| path::stored_repo_path(prefix, old, toplevel));
    let status = status_of(
        previous.as_deref(),
        named.map(|name| name.status),
        row.counts,
    );
    Some((
        row.path,
        previous_repo_path,
        StoredFileChange::record(path, previous, status, row.counts, None),
    ))
}

fn status_of(
    previous: Option<&str>,
    named: Option<FileChangeStatus>,
    counts: FileChangeStats,
) -> FileChangeStatus {
    match (previous, named) {
        (Some(_), _) => FileChangeStatus::Modified,
        (None, Some(status)) => status,
        (None, None) => inferred_status(counts),
    }
}

fn inferred_status(counts: FileChangeStats) -> FileChangeStatus {
    match counts {
        FileChangeStats::Lines { added: 0, deleted } if deleted > 0 => FileChangeStatus::Deleted,
        FileChangeStats::Lines { deleted: 0, added } if added > 0 => FileChangeStatus::Added,
        FileChangeStats::Lines { .. }
        | FileChangeStats::Binary
        | FileChangeStats::Oversized
        | FileChangeStats::Unavailable => FileChangeStatus::Modified,
    }
}

fn parse_numstat(bytes: &[u8]) -> Result<Vec<NumstatRow>, SnapshotError> {
    let mut cursor = NulCursor { rest: bytes };
    let mut rows = Vec::new();
    while !cursor.is_empty() {
        let line = cursor.next_field()?;
        let mut fields = line.splitn(3, '\t');
        let added = fields
            .next()
            .ok_or_else(|| SnapshotError::Failed("numstat missing a count".into()))?;
        let deleted = fields
            .next()
            .ok_or_else(|| SnapshotError::Failed("numstat missing a count".into()))?;
        let path = fields.next().unwrap_or("");
        let (path, previous) = if path.is_empty() {
            let old = cursor.next_field()?;
            let new = cursor.next_field()?;
            (new.to_owned(), Some(old.to_owned()))
        } else {
            (path.to_string(), None)
        };
        rows.push(NumstatRow {
            counts: parse_counts(added, deleted)?,
            path,
            previous,
        });
    }
    Ok(rows)
}

fn parse_counts(added: &str, deleted: &str) -> Result<FileChangeStats, SnapshotError> {
    match (parse_count(added)?, parse_count(deleted)?) {
        (Some(added), Some(deleted)) => Ok(FileChangeStats::Lines { added, deleted }),
        _ => Ok(FileChangeStats::Binary),
    }
}

fn parse_count(value: &str) -> Result<Option<u64>, SnapshotError> {
    if value.is_empty() || value == "-" {
        Ok(None)
    } else {
        value
            .parse()
            .map(Some)
            .map_err(|_| SnapshotError::Failed(format!("invalid numstat count {value}")))
    }
}

fn parse_name_status(bytes: &[u8]) -> Result<BTreeMap<String, NamedStatus>, SnapshotError> {
    let mut cursor = NulCursor { rest: bytes };
    let mut records = BTreeMap::new();
    while !cursor.is_empty() {
        let raw = cursor.next_field()?;
        let (path, record) = if raw.starts_with('R') || raw.starts_with('C') {
            let old = cursor.next_field()?;
            let new = cursor.next_field()?;
            (
                new,
                NamedStatus {
                    status: FileChangeStatus::Modified,
                    previous: Some(old.to_owned()),
                },
            )
        } else {
            (
                cursor.next_field()?,
                NamedStatus {
                    status: status_letter(raw),
                    previous: None,
                },
            )
        };
        records.insert(path.to_owned(), record);
    }
    Ok(records)
}

fn status_letter(raw: &str) -> FileChangeStatus {
    match raw.chars().next() {
        Some('A') => FileChangeStatus::Added,
        Some('D') => FileChangeStatus::Deleted,
        _ => FileChangeStatus::Modified,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changes(numstat: &[u8], status: &[u8], prefix: &str) -> Vec<StoredFileChange> {
        parsed_changes(numstat, status, prefix, Path::new("/repo"))
            .unwrap()
            .into_iter()
            .map(|(_, _, change)| change)
            .collect()
    }

    #[test]
    fn git_command_timeout_abandons_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let error = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(run_git(
                dir.path(),
                &["-c", "alias.hang=!sleep 30", "hang"],
                None,
                &CancellationToken::new(),
                1024,
                Duration::from_millis(200),
            ));
        assert!(matches!(
            error,
            Err(SnapshotError::Failed(message)) if message == "git command timed out"
        ));
    }

    #[tokio::test]
    async fn snapshot_coverage_includes_unchanged_paths() {
        let project = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            assert!(std::process::Command::new("git")
                .args(args)
                .current_dir(project.path())
                .status()
                .unwrap()
                .success());
        };
        run(&["init"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        std::fs::write(project.path().join("unchanged.txt"), "same\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-m", "base"]);

        let root = find_repository(project.path(), &CancellationToken::new())
            .await
            .unwrap()
            .unwrap();
        let baseline = write_baseline(scratch.path(), root, &CancellationToken::new())
            .await
            .unwrap();
        let snapshot = diff_baseline(&baseline, &CancellationToken::new())
            .await
            .unwrap();

        assert!(snapshot.changes.is_empty());
    }

    #[tokio::test]
    async fn command_timeout_covers_waiting_after_stdout_closes() {
        let dir = tempfile::tempdir().unwrap();
        let result = run_git(
            dir.path(),
            &["-c", "alias.hang=!exec 1>&-; sleep 30", "hang"],
            None,
            &CancellationToken::new(),
            1024,
            Duration::from_millis(100),
        )
        .await;
        assert!(
            matches!(result, Err(SnapshotError::Failed(message)) if message == "git command timed out")
        );
    }

    #[tokio::test]
    async fn noisy_stderr_is_drained_without_blocking_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let result = run_git(
            dir.path(),
            &[
                "-c",
                "alias.noisy=!head -c 131072 /dev/zero >&2; printf done",
                "noisy",
            ],
            None,
            &CancellationToken::new(),
            1024,
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(result, b"done");
    }

    #[test]
    fn tab_and_newline_characters_remain_part_of_git_paths() {
        let files = changes(b"1\t2\todd\tfile\n.txt\0", b"M\0odd\tfile\n.txt\0", "");
        assert_eq!(files[0].summary.path, "odd\tfile\n.txt");
        assert_eq!(files[0].summary.stats.lines().unwrap(), (1, 2));
    }

    #[test]
    fn numstat_keeps_rename_paths_and_marks_missing_line_counts_binary() {
        let numstat =
            b"0\t1\tkeep.txt\x00-\t-\tsub/bin.dat\x001\t0\t\x00sub/old.txt\x00sub/new.txt\x00";
        let status = b"D\0keep.txt\0A\0sub/bin.dat\0R066\0sub/old.txt\0sub/new.txt\0";
        let files = changes(numstat, status, "sub");
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].summary.path, "bin.dat");
        assert_eq!(files[0].summary.stats, FileChangeStats::Binary);
        assert_eq!(files[1].summary.path, "new.txt");
        assert_eq!(files[1].summary.previous_path.as_deref(), Some("old.txt"));
        assert_eq!(files[1].summary.status, FileChangeStatus::Modified);
        assert_eq!(files[1].summary.stats.lines().unwrap(), (1, 0));
    }

    #[test]
    fn sibling_paths_do_not_enter_a_subdirectory_project() {
        let numstat = b"1\t1\tproj/a.txt\x000\t1\tsibling/b.txt\0";
        let status = b"M\0proj/a.txt\0D\0sibling/b.txt\0";
        let files = changes(numstat, status, "proj");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].summary.path, "a.txt");
    }

    #[test]
    fn a_missing_numstat_count_is_binary_without_line_counts() {
        let files = changes(b"-\t3\tfile.txt\0", b"M\0file.txt\0", "");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].summary.stats, FileChangeStats::Binary);
        assert_eq!(files[0].summary.status, FileChangeStatus::Modified);
    }

    #[test]
    fn missing_name_status_infers_added_deleted_and_keeps_renames_modified() {
        let numstat = b"2\t0\tnew.txt\x000\t4\tgone.txt\x001\t1\t\x00old.txt\x00moved.txt\x00";
        let files = changes(numstat, b"", "");
        assert_eq!(files[0].summary.path, "new.txt");
        assert_eq!(files[0].summary.status, FileChangeStatus::Added);
        assert_eq!(files[1].summary.path, "gone.txt");
        assert_eq!(files[1].summary.status, FileChangeStatus::Deleted);
        assert_eq!(files[2].summary.path, "moved.txt");
        assert_eq!(files[2].summary.previous_path.as_deref(), Some("old.txt"));
        assert_eq!(files[2].summary.status, FileChangeStatus::Modified);
    }
}
