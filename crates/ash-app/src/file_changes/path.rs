//! Stored paths use `/`. Paths inside the project are relative; paths outside are absolute.

use std::path::{Component, Path, PathBuf};

pub(super) fn resolve(project: &Path, requested: &Path) -> PathBuf {
    let full = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        project.join(requested)
    };
    // Resolve existing components through the filesystem before appending missing
    // descendants. Lexical `..` removal would change paths that cross symlinks.
    if let Ok(resolved) = std::fs::canonicalize(&full) {
        return resolved;
    }
    full.ancestors()
        .skip(1)
        .find_map(|ancestor| {
            let resolved = std::fs::canonicalize(ancestor).ok()?;
            let suffix = full.strip_prefix(ancestor).ok()?;
            Some(resolved.join(suffix))
        })
        .unwrap_or(full)
}

pub(super) fn display_path(project: &Path, path: &Path) -> String {
    path.strip_prefix(project)
        .map(components)
        .unwrap_or_else(|_| absolute(path))
}

pub(super) fn components(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::RootDir => None,
            other => Some(other.as_os_str().to_string_lossy().into_owned()),
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Project-relative git path. `None` when `repo_path` is outside `prefix`.
pub(super) fn project_relative(prefix: &str, repo_path: &str) -> Option<String> {
    if prefix.is_empty() {
        Some(repo_path.to_string())
    } else if repo_path == prefix {
        Some(String::new())
    } else {
        repo_path
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix('/'))
            .map(str::to_string)
    }
}

pub(super) fn stored_repo_path(prefix: &str, repo_path: &str, toplevel: &Path) -> String {
    project_relative(prefix, repo_path).unwrap_or_else(|| absolute(&toplevel.join(repo_path)))
}

fn absolute(path: &Path) -> String {
    let body = components(path);
    if path.is_absolute() {
        format!("/{body}")
    } else {
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn parent_components_follow_symlinks_for_existing_and_new_files() {
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let nested = outside.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        std::os::unix::fs::symlink(&nested, project.path().join("link")).unwrap();
        std::fs::write(outside.path().join("target.txt"), "outside").unwrap();
        std::fs::write(project.path().join("target.txt"), "inside").unwrap();

        let existing = resolve(project.path(), Path::new("link/../target.txt"));
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "outside");
        assert_eq!(existing, outside.path().join("target.txt"));
        assert_eq!(
            resolve(project.path(), Path::new("link/../new.txt")),
            outside.path().join("new.txt")
        );
        assert_eq!(
            resolve(project.path(), Path::new("link/../new/child.txt")),
            outside.path().join("new/child.txt")
        );
        assert_eq!(
            display_path(project.path(), &existing),
            existing.to_string_lossy()
        );
    }

    #[test]
    fn project_relative_keeps_children_and_drops_siblings() {
        assert_eq!(
            project_relative("proj", "proj/a.txt").as_deref(),
            Some("a.txt")
        );
        assert_eq!(project_relative("proj", "proj").as_deref(), Some(""));
        assert_eq!(project_relative("proj", "sibling/b.txt"), None);
        assert_eq!(project_relative("proj", "project/a.txt"), None);
        assert_eq!(project_relative("", "a.txt").as_deref(), Some("a.txt"));
    }

    #[test]
    fn display_path_is_relative_inside_the_project_and_absolute_outside() {
        let project = Path::new("/repo/proj");
        assert_eq!(
            display_path(project, Path::new("/repo/proj/a.txt")),
            "a.txt"
        );
        assert_eq!(
            display_path(project, Path::new("/tmp/outside.txt")),
            "/tmp/outside.txt"
        );
    }
}
