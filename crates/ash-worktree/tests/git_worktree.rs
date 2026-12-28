use ash_app::plugin::WorktreeProvider;
use ash_core::{AppError, AshError};
use ash_worktree::GitWorktree;
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::TempDir;

fn null_device() -> &'static str {
    if cfg!(windows) {
        "NUL"
    } else {
        "/dev/null"
    }
}

fn git_output(dir: &Path, args: &[&str]) -> std::process::Output {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .arg("--no-pager")
        .arg("-c")
        .arg(format!("core.hooksPath={}", null_device()))
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null_device())
        .env("GIT_CONFIG_SYSTEM", null_device())
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Ash Test")
        .env("GIT_AUTHOR_EMAIL", "ash@example.invalid")
        .env("GIT_COMMITTER_NAME", "Ash Test")
        .env("GIT_COMMITTER_EMAIL", "ash@example.invalid")
        .stdin(Stdio::null());
    command.output().expect("run git")
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let output = git_output(dir, args);
    assert!(
        output.status.success(),
        "git {:?} failed in {}: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn branch_exists(repo: &Path, branch: &str) -> bool {
    git_output(
        repo,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .status
    .success()
}

fn make_repo() -> (TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    git_ok(&repo, &["config", "user.name", "Ash Test"]);
    git_ok(&repo, &["config", "user.email", "ash@example.invalid"]);
    fs::write(repo.join("tracked.txt"), "committed\n").unwrap();
    git_ok(&repo, &["add", "tracked.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "initial"]);
    (temp, repo)
}

fn worktree_parent(temp: &TempDir) -> PathBuf {
    let parent = temp.path().join("worktrees");
    fs::create_dir_all(&parent).unwrap();
    parent
}

#[tokio::test]
async fn verifies_branch_even_when_a_tag_has_the_same_name() {
    let (temp, repo) = make_repo();
    git_ok(&repo, &["tag", "feature"]);
    let directory = worktree_parent(&temp).join("session-1");
    GitWorktree
        .create(&repo, &directory, "feature", None)
        .await
        .unwrap();
    GitWorktree
        .verify(&repo, &directory, "feature")
        .await
        .unwrap();
}

#[tokio::test]
async fn creates_independent_worktree_from_head_without_switching_project() {
    let (temp, repo) = make_repo();
    let head = git_ok(&repo, &["rev-parse", "HEAD"]).trim().to_owned();
    fs::write(repo.join("tracked.txt"), "uncommitted\n").unwrap();
    fs::write(repo.join("staged.txt"), "staged\n").unwrap();
    git_ok(&repo, &["add", "staged.txt"]);
    fs::write(repo.join("untracked.txt"), "untracked\n").unwrap();

    let directory = worktree_parent(&temp).join("session-1");
    GitWorktree
        .create(&repo, &directory, "feature/new", None)
        .await
        .unwrap();

    assert_eq!(
        git_ok(&repo, &["symbolic-ref", "--short", "HEAD"]).trim(),
        "main"
    );
    assert_eq!(git_ok(&repo, &["rev-parse", "HEAD"]).trim(), head);
    assert_eq!(
        fs::read_to_string(repo.join("tracked.txt")).unwrap(),
        "uncommitted\n"
    );
    assert!(repo.join("staged.txt").exists());
    assert!(repo.join("untracked.txt").exists());

    assert_eq!(
        git_ok(&directory, &["symbolic-ref", "--short", "HEAD"]).trim(),
        "feature/new"
    );
    assert_eq!(git_ok(&directory, &["rev-parse", "HEAD"]).trim(), head);
    assert_eq!(
        fs::read_to_string(directory.join("tracked.txt")).unwrap(),
        "committed\n"
    );
    assert!(!directory.join("staged.txt").exists());
    assert!(!directory.join("untracked.txt").exists());

    GitWorktree
        .verify(&repo, &directory, "feature/new")
        .await
        .unwrap();
}

#[tokio::test]
async fn creates_from_an_exact_remote_tracking_ref_without_changing_the_checkout() {
    let (temp, repo) = make_repo();
    let original = git_ok(&repo, &["rev-parse", "HEAD"]);
    git_ok(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git_ok(&repo, &["commit", "--allow-empty", "-m", "local only"]);
    git_ok(&repo, &["tag", "origin/main"]);
    let directory = worktree_parent(&temp).join("session-1");
    GitWorktree
        .create(&repo, &directory, "topic", Some("refs/remotes/origin/main"))
        .await
        .unwrap();
    assert_eq!(git_ok(&directory, &["rev-parse", "HEAD"]), original);
    assert_ne!(git_ok(&repo, &["rev-parse", "HEAD"]), original);
}

#[tokio::test]
async fn missing_or_invalid_base_never_creates_a_branch() {
    let (temp, repo) = make_repo();
    git_ok(&repo, &["tag", "v1"]);
    let directory = worktree_parent(&temp).join("session-1");
    for base in [
        "refs/heads/gone",
        "refs/heads/main~0",
        "refs/tags/v1",
        "HEAD",
        "--detach",
        "",
    ] {
        assert!(GitWorktree
            .create(&repo, &directory, "topic", Some(base))
            .await
            .is_err());
        assert!(!directory.exists());
        assert!(!branch_exists(&repo, "topic"));
    }
}

#[tokio::test]
async fn rejects_existing_branch_without_deleting_it_or_creating_directory() {
    let (temp, repo) = make_repo();
    git_ok(&repo, &["branch", "existing"]);
    let branch_head = git_ok(&repo, &["rev-parse", "existing"]).trim().to_owned();
    let directory = worktree_parent(&temp).join("session-1");

    let error = GitWorktree
        .create(&repo, &directory, "existing", None)
        .await
        .unwrap_err();

    assert!(matches!(error, AshError::App(AppError::Conflict)));
    assert!(!directory.exists());
    assert_eq!(
        git_ok(&repo, &["rev-parse", "existing"]).trim(),
        branch_head
    );
    assert_eq!(
        git_ok(&repo, &["symbolic-ref", "--short", "HEAD"]).trim(),
        "main"
    );
}

#[tokio::test]
async fn rejects_existing_directory_without_touching_contents_or_branch() {
    let (temp, repo) = make_repo();
    let directory = worktree_parent(&temp).join("taken");
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("keep.txt"), "user work\n").unwrap();

    let error = GitWorktree
        .create(&repo, &directory, "new-branch", None)
        .await
        .unwrap_err();

    assert!(matches!(error, AshError::App(AppError::Conflict)));
    assert_eq!(
        fs::read_to_string(directory.join("keep.txt")).unwrap(),
        "user work\n"
    );
    assert!(!branch_exists(&repo, "new-branch"));
}

#[tokio::test]
async fn rejects_project_subdirectory_and_non_repository() {
    let (temp, repo) = make_repo();
    let subdir = repo.join("nested");
    fs::create_dir(&subdir).unwrap();
    let directory = worktree_parent(&temp).join("session-1");

    let error = GitWorktree
        .create(&subdir, &directory, "new-branch", None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("repository root"));
    assert!(!directory.exists());
    assert!(!branch_exists(&repo, "new-branch"));

    let plain = temp.path().join("plain");
    fs::create_dir(&plain).unwrap();
    assert!(GitWorktree
        .create(&plain, &directory, "new-branch", None)
        .await
        .is_err());
    assert!(!directory.exists());
    assert!(!branch_exists(&repo, "new-branch"));
}

#[tokio::test]
async fn rejects_dangerous_branch_names() {
    let (temp, repo) = make_repo();
    let parent = worktree_parent(&temp);
    let names = [
        "",
        "-force",
        "--force",
        "../escape",
        "a..b",
        "a@{b}",
        "foo.lock",
        ".hidden",
        "nested/.hidden",
        "a b",
        "a\tb",
        "a~b",
        "a^b",
        "a:b",
        "a?b",
        "a*b",
        "a[b",
        "a\\b",
        "trailing/",
        "/leading",
        "a//b",
        "HEAD",
        "@",
        "trailing.",
        "line\nbreak",
        "refs.lock/x",
    ];
    for (index, name) in names.into_iter().enumerate() {
        let directory = parent.join(format!("branch-{index}"));
        let result = GitWorktree.create(&repo, &directory, name, None).await;
        assert!(result.is_err(), "branch {name:?} should be rejected");
        assert!(!directory.exists(), "branch {name:?} created a directory");
    }
    assert_eq!(
        git_ok(&repo, &["branch", "--format=%(refname:short)"]).trim(),
        "main"
    );
}

#[tokio::test]
async fn rejects_dangerous_worktree_paths() {
    let (temp, repo) = make_repo();
    let parent = worktree_parent(&temp);

    assert!(GitWorktree
        .create(&repo, Path::new("relative-worktree"), "branch-a", None)
        .await
        .is_err());

    let traversal = parent.join("nested").join("..").join("escape");
    assert!(GitWorktree
        .create(&repo, &traversal, "branch-b", None)
        .await
        .is_err());
    assert!(!parent.join("escape").exists());

    let git_metadata = repo.join(".git").join("ash-worktree");
    assert!(GitWorktree
        .create(&repo, &git_metadata, "branch-c", None)
        .await
        .is_err());
    assert!(!git_metadata.exists());

    let error = GitWorktree
        .create(&repo, &repo, "branch-d", None)
        .await
        .unwrap_err();
    assert!(matches!(error, AshError::App(AppError::Conflict)));

    let missing_parent = temp.path().join("missing").join("session");
    assert!(GitWorktree
        .create(&repo, &missing_parent, "branch-e", None)
        .await
        .is_err());
    assert!(!missing_parent.exists());

    assert!(GitWorktree
        .create(&repo, Path::new("/"), "branch-f", None)
        .await
        .is_err());

    let directory = parent.join("valid");
    assert!(GitWorktree
        .create(Path::new("repo"), &directory, "branch-g", None)
        .await
        .is_err());
    assert!(!directory.exists());

    for branch in [
        "branch-a", "branch-b", "branch-c", "branch-d", "branch-e", "branch-f", "branch-g",
    ] {
        assert!(!branch_exists(&repo, branch));
    }
}

#[cfg(unix)]
struct RestoreEnv(Vec<(&'static str, Option<OsString>)>);

#[cfg(unix)]
impl Drop for RestoreEnv {
    fn drop(&mut self) {
        for (name, value) in self.0.drain(..) {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ignores_git_environment_and_disables_hooks() {
    use std::os::unix::fs::PermissionsExt;

    let (temp, repo) = make_repo();
    let other = temp.path().join("other");
    fs::create_dir(&other).unwrap();
    git_ok(&other, &["init", "-q", "-b", "other"]);
    git_ok(&other, &["config", "user.name", "Ash Test"]);
    git_ok(&other, &["config", "user.email", "ash@example.invalid"]);
    fs::write(other.join("tracked.txt"), "other\n").unwrap();
    git_ok(&other, &["add", "tracked.txt"]);
    git_ok(&other, &["commit", "-q", "-m", "other"]);

    let marker_default = temp.path().join("default-hook-ran");
    let marker_config = temp.path().join("config-hook-ran");
    let default_hook = repo.join(".git/hooks/post-checkout");
    fs::write(
        &default_hook,
        format!(
            "#!/bin/sh\necho ran > '{}'\nexit 1\n",
            marker_default.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&default_hook, fs::Permissions::from_mode(0o755)).unwrap();

    let hooks_dir = temp.path().join("custom-hooks");
    fs::create_dir(&hooks_dir).unwrap();
    let custom_hook = hooks_dir.join("post-checkout");
    fs::write(
        &custom_hook,
        format!(
            "#!/bin/sh\necho ran > '{}'\nexit 1\n",
            marker_config.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&custom_hook, fs::Permissions::from_mode(0o755)).unwrap();
    git_ok(
        &repo,
        &["config", "core.hooksPath", hooks_dir.to_str().unwrap()],
    );

    let global_config = temp.path().join("global.gitconfig");
    fs::write(
        &global_config,
        format!("[core]\n\thooksPath = {}\n", hooks_dir.display()),
    )
    .unwrap();

    let names = [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_KEY_0",
        "GIT_CONFIG_VALUE_0",
        "GIT_EXEC_PATH",
        "GIT_TEMPLATE_DIR",
        "GIT_NAMESPACE",
        "GIT_TERMINAL_PROMPT",
        "GIT_OPTIONAL_LOCKS",
        "GIT_PAGER",
        "HOME",
    ];
    let saved = names
        .iter()
        .map(|name| (*name, std::env::var_os(name)))
        .collect();
    let values: [(&str, OsString); 19] = [
        ("GIT_DIR", other.join(".git").into_os_string()),
        ("GIT_WORK_TREE", other.clone().into_os_string()),
        ("GIT_INDEX_FILE", other.join(".git/index").into_os_string()),
        ("GIT_COMMON_DIR", other.join(".git").into_os_string()),
        (
            "GIT_OBJECT_DIRECTORY",
            other.join(".git/objects").into_os_string(),
        ),
        (
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            other.join(".git/objects").into_os_string(),
        ),
        ("GIT_CONFIG_GLOBAL", global_config.clone().into_os_string()),
        ("GIT_CONFIG_SYSTEM", global_config.clone().into_os_string()),
        (
            "GIT_CONFIG_PARAMETERS",
            format!("'core.hooksPath={}'", hooks_dir.display()).into(),
        ),
        ("GIT_CONFIG_COUNT", "1".into()),
        ("GIT_CONFIG_KEY_0", "core.hooksPath".into()),
        ("GIT_CONFIG_VALUE_0", hooks_dir.clone().into_os_string()),
        ("GIT_EXEC_PATH", "/nonexistent".into()),
        ("GIT_TEMPLATE_DIR", "/nonexistent".into()),
        ("GIT_NAMESPACE", "evil".into()),
        ("GIT_TERMINAL_PROMPT", "1".into()),
        ("GIT_OPTIONAL_LOCKS", "1".into()),
        ("GIT_PAGER", "false".into()),
        ("HOME", other.clone().into_os_string()),
    ];
    for (name, value) in values {
        std::env::set_var(name, value);
    }
    let _restore = RestoreEnv(saved);

    let directory = worktree_parent(&temp).join("env-safe");
    GitWorktree
        .create(&repo, &directory, "env-safe", None)
        .await
        .unwrap();

    assert!(!marker_default.exists());
    assert!(!marker_config.exists());
    assert_eq!(
        git_ok(&directory, &["symbolic-ref", "--short", "HEAD"]).trim(),
        "env-safe"
    );
    assert_eq!(
        fs::read_to_string(directory.join("tracked.txt")).unwrap(),
        "committed\n"
    );
    assert_eq!(
        git_ok(&repo, &["rev-parse", "HEAD"]).trim(),
        git_ok(&directory, &["rev-parse", "HEAD"]).trim()
    );
    assert!(!branch_exists(&other, "env-safe"));
}

#[tokio::test]
async fn verifies_repository_branch_and_directory() {
    let (temp, repo) = make_repo();
    let (other_temp, other) = make_repo();
    let _keep = other_temp;
    let parent = worktree_parent(&temp);
    let directory = parent.join("session-1");
    GitWorktree
        .create(&repo, &directory, "feature/verify", None)
        .await
        .unwrap();

    GitWorktree
        .verify(&repo, &directory, "feature/verify")
        .await
        .unwrap();
    GitWorktree.verify(&repo, &repo, "main").await.unwrap();
    assert!(GitWorktree.verify(&repo, &directory, "main").await.is_err());
    assert!(GitWorktree
        .verify(&repo, &repo, "feature/verify")
        .await
        .is_err());
    assert!(GitWorktree
        .verify(&other, &directory, "feature/verify")
        .await
        .is_err());

    let subdir = repo.join("subdir");
    fs::create_dir(&subdir).unwrap();
    assert!(GitWorktree
        .verify(&subdir, &directory, "feature/verify")
        .await
        .is_err());

    let nested = directory.join("nested");
    fs::create_dir(&nested).unwrap();
    assert!(GitWorktree
        .verify(&repo, &nested, "feature/verify")
        .await
        .is_err());

    let plain = temp.path().join("plain");
    fs::create_dir(&plain).unwrap();
    assert!(GitWorktree
        .verify(&repo, &plain, "feature/verify")
        .await
        .is_err());
    assert!(GitWorktree
        .verify(&repo, &parent.join("missing"), "feature/verify")
        .await
        .is_err());
    assert!(GitWorktree
        .verify(&repo, &directory, "-dangerous")
        .await
        .is_err());
    assert!(GitWorktree
        .verify(&repo, &directory, "../escape")
        .await
        .is_err());

    git_ok(&directory, &["checkout", "-q", "-b", "other"]);
    assert!(GitWorktree
        .verify(&repo, &directory, "feature/verify")
        .await
        .is_err());
    GitWorktree
        .verify(&repo, &directory, "other")
        .await
        .unwrap();

    git_ok(&directory, &["checkout", "-q", "--detach", "HEAD"]);
    assert!(GitWorktree
        .verify(&repo, &directory, "other")
        .await
        .is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_symlink_redirection_for_worktree_paths() {
    use std::os::unix::fs::symlink;

    let (temp, repo) = make_repo();
    let parent = worktree_parent(&temp);
    let directory = parent.join("session-1");
    GitWorktree
        .create(&repo, &directory, "feature/symlink", None)
        .await
        .unwrap();

    let link = temp.path().join("linked-worktree");
    symlink(&directory, &link).unwrap();
    assert!(GitWorktree
        .verify(&repo, &link, "feature/symlink")
        .await
        .is_err());

    let real_parent = temp.path().join("real-parent");
    fs::create_dir(&real_parent).unwrap();
    let linked_parent = temp.path().join("linked-parent");
    symlink(&real_parent, &linked_parent).unwrap();
    let nested = linked_parent.join("session-2");
    assert!(GitWorktree
        .create(&repo, &nested, "feature/symlink-2", None)
        .await
        .is_err());
    assert!(!real_parent.join("session-2").exists());
    assert!(!branch_exists(&repo, "feature/symlink-2"));
}

#[tokio::test]
async fn removal_requires_a_clean_matching_tree_and_retains_the_branch() {
    let (temp, repo) = make_repo();
    let tree = worktree_parent(&temp).join("task");
    GitWorktree
        .create(&repo, &tree, "topic", None)
        .await
        .unwrap();
    assert!(GitWorktree.remove(&repo, &tree, "main").await.is_err());
    fs::write(tree.join("tracked.txt"), "modified").unwrap();
    git_ok(&tree, &["add", "tracked.txt"]);
    assert!(GitWorktree.remove(&repo, &tree, "topic").await.is_err());
    git_ok(&tree, &["restore", "--staged", "--worktree", "tracked.txt"]);
    let local = tree.join("local.env");
    fs::write(&local, "local").unwrap();
    assert!(GitWorktree.remove(&repo, &tree, "topic").await.is_err());
    fs::write(repo.join(".git/info/exclude"), "local.env\n").unwrap();
    assert!(GitWorktree.remove(&repo, &tree, "topic").await.is_err());
    assert_eq!(fs::read_to_string(&local).unwrap(), "local");
    fs::remove_file(local).unwrap();
    GitWorktree.remove(&repo, &tree, "topic").await.unwrap();
    assert!(!tree.exists());
    assert!(branch_exists(&repo, "topic"));
}
