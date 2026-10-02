use std::{path::PathBuf, sync::Arc, time::Instant};

use ash_core::{define_tool, CancellationToken, Tool, ToolError, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::path::Workspace;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Replacement {
    /// Exact text from the latest read, preserving whitespace and excluding line numbers
    /// and truncation markers. Include just enough context to match exactly once.
    old_text: String,
    /// Replacement text; must differ from oldText. Preserve unchanged context included
    /// in oldText. Use an empty string to delete the entire match.
    new_text: String,
}

#[derive(Deserialize, JsonSchema)]
struct EditArgs {
    /// File path, relative to the working directory or absolute
    path: String,
    /// Non-overlapping replacements matched against the original file, not incrementally.
    /// Merge overlapping changes into one replacement.
    edits: Vec<Replacement>,
}

pub fn tool(working_dir: Arc<Workspace>) -> Result<Arc<dyn Tool>, ToolError> {
    define_tool(
        "edit",
        "Edit one existing UTF-8 file using exact text replacements. Read the file first. Do not run an edit concurrently with other reads or writes of the same file. If any replacement fails, no changes are written; reread before retrying.",
        move |ctx, args: EditArgs| {
            let working_dir = Arc::clone(&working_dir);
            let deadline = ctx.require_deadline();
            let cancellation = ctx.cancellation;
            async move {
                let deadline = deadline?;
                let count = args.edits.len();
                let result =
                    edit_file(&working_dir, &args.path, args.edits, cancellation, deadline).await?;
                let text = format!(
                    "Successfully replaced {} block(s) in {}.",
                    count,
                    result.display()
                );
                Ok(ToolOutput::from(text))
            }
        },
    )
}

async fn edit_file(
    workspace: &Workspace,
    requested: &str,
    edits: Vec<Replacement>,
    cancellation: CancellationToken,
    deadline: Instant,
) -> Result<PathBuf, ToolError> {
    let requested = requested.to_string();
    crate::path::ensure_running(&cancellation, deadline)?;
    let path = workspace.path(&requested);
    crate::path::run_file_mutation(cancellation, deadline, move |cancellation, deadline| {
        let reported_path = path.full_path().to_path_buf();
        let path = path
            .write_target()
            .map_err(|error| ToolError::Execution(format!("cannot edit file: {error}")))?;
        crate::path::ensure_running(&cancellation, deadline)?;
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        crate::path::ensure_running(&cancellation, deadline)?;
        let mut file = path
            .open_with(&options)
            .map_err(|error| ToolError::Execution(format!("cannot open file: {error}")))?;

        let permissions = file
            .metadata()
            .map_err(|error| ToolError::Execution(format!("cannot inspect file: {error}")))?
            .permissions();
        let raw = crate::path::read_all(&mut file, &cancellation, deadline)?;
        let original = String::from_utf8(raw).map_err(|error| {
            ToolError::Execution(format!("cannot read file: {}", error.utf8_error()))
        })?;
        let (bom, content) = original
            .strip_prefix('\u{feff}')
            .map_or(("", original.as_str()), |content| ("\u{feff}", content));
        let edited = apply_edits(content, &edits)?;
        let content = format!("{bom}{edited}");

        if original == content {
            return Err(ToolError::Execution(
                "edits did not change the resulting file".to_string(),
            ));
        }
        path.atomic_write(
            content.as_bytes(),
            Some(permissions),
            &cancellation,
            deadline,
        )?;
        Ok(reported_path)
    })
    .await
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn apply_edits(content: &str, edits: &[Replacement]) -> Result<String, ToolError> {
    if edits.is_empty() {
        return Err(ToolError::Execution(
            "edits must contain at least one replacement".into(),
        ));
    }

    let (normalized, boundaries) = normalize_with_boundaries(content);
    let mut matches = Vec::with_capacity(edits.len());
    for (index, edit) in edits.iter().enumerate() {
        let old_text = normalize_newlines(&edit.old_text);
        let new_text = normalize_newlines(&edit.new_text);
        if old_text.is_empty() {
            return Err(ToolError::Execution(format!(
                "edits[{index}].oldText must not be empty"
            )));
        }
        if old_text == new_text {
            return Err(ToolError::Execution(format!(
                "edits[{index}] does not change the file"
            )));
        }
        let occurrences = normalized
            .match_indices(&old_text)
            .map(|(start, _)| start)
            .collect::<Vec<_>>();
        if occurrences.len() > 1 {
            return Err(ToolError::Execution(format!(
                "edits[{index}].oldText matches {} locations; include more context",
                occurrences.len()
            )));
        }
        let start = occurrences
            .first()
            .copied()
            .ok_or_else(|| ToolError::Execution(format!("edits[{index}].oldText was not found")))?;
        matches.push((start, start + old_text.len(), index));
    }

    matches.sort_unstable_by_key(|(start, _, _)| *start);
    if matches.windows(2).any(|pair| pair[1].0 < pair[0].1) {
        return Err(ToolError::Execution(
            "edits contain overlapping oldText regions; merge them into one replacement".into(),
        ));
    }

    let mut result = content.to_string();
    for (start, end, index) in matches.into_iter().rev() {
        let start = boundaries[start];
        let end = boundaries[end];
        let line_ending = replacement_line_ending(content, start, end);
        let replacement = normalize_newlines(&edits[index].new_text);
        let replacement = replacement.replace('\n', line_ending);
        result.replace_range(start..end, &replacement);
    }
    Ok(result)
}

fn replacement_line_ending(content: &str, start: usize, end: usize) -> &'static str {
    fn first(text: &str) -> Option<&'static str> {
        let bytes = text.as_bytes();
        bytes
            .iter()
            .enumerate()
            .find_map(|(index, byte)| match byte {
                b'\r' if bytes.get(index + 1) == Some(&b'\n') => Some("\r\n"),
                b'\r' => Some("\r"),
                b'\n' => Some("\n"),
                _ => None,
            })
    }

    first(&content[start..end])
        .or_else(|| first(&content[end..]))
        .or_else(|| {
            let prefix = &content[..start];
            prefix.rfind(['\r', '\n']).and_then(|position| {
                let start = if prefix.as_bytes()[position] == b'\n'
                    && position > 0
                    && prefix.as_bytes()[position - 1] == b'\r'
                {
                    position - 1
                } else {
                    position
                };
                first(&prefix[start..])
            })
        })
        .unwrap_or("\n")
}

fn normalize_with_boundaries(content: &str) -> (String, Vec<usize>) {
    let bytes = content.as_bytes();
    let mut normalized = Vec::with_capacity(bytes.len());
    let mut boundaries = Vec::with_capacity(bytes.len() + 1);
    boundaries.push(0);
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        index += 1;
        if byte == b'\r' {
            if bytes.get(index) == Some(&b'\n') {
                index += 1;
            }
            normalized.push(b'\n');
        } else {
            normalized.push(byte);
        }
        boundaries.push(index);
    }
    (
        String::from_utf8(normalized).expect("normalized UTF-8"),
        boundaries,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn replacement(old_text: &str, new_text: &str) -> Replacement {
        Replacement {
            old_text: old_text.into(),
            new_text: new_text.into(),
        }
    }

    #[test]
    fn applies_disjoint_edits_against_the_original_file() {
        let edited = apply_edits(
            "one two three",
            &[replacement("one", "1"), replacement("three", "3")],
        )
        .unwrap();

        assert_eq!(edited, "1 two 3");
    }

    #[test]
    fn rejects_duplicate_and_overlapping_matches() {
        assert!(apply_edits("one one", &[replacement("one", "1")]).is_err());
        assert!(apply_edits(
            "one two",
            &[replacement("one two", "all"), replacement("two", "2")]
        )
        .is_err());
    }

    #[test]
    fn normalizes_line_endings_for_matching() {
        let edited = apply_edits("one\r\ntwo\r\n", &[replacement("one\ntwo", "three")]).unwrap();

        assert_eq!(edited, "three\r\n");
    }

    #[test]
    fn preserves_unedited_mixed_line_endings() {
        let original = "before\r\nchange\nafter\r\nlast\n";
        let edited = apply_edits(original, &[replacement("change", "changed")]).unwrap();

        assert_eq!(edited, "before\r\nchanged\nafter\r\nlast\n");
    }

    #[test]
    fn inherits_previous_line_ending_when_replacing_unterminated_last_line() {
        for ending in ["\r\n", "\n", "\r"] {
            let original = format!("aaa{ending}bbb");
            let edited = apply_edits(&original, &[replacement("bbb", "x\ny")]).unwrap();
            assert_eq!(edited, format!("aaa{ending}x{ending}y"));
        }
    }

    #[test]
    fn replaces_multiline_match_without_changing_surrounding_endings() {
        let original = "before\nalpha\r\nbeta\nafter\r\n";
        let edited = apply_edits(original, &[replacement("alpha\nbeta", "new\nvalue")]).unwrap();

        assert_eq!(edited, "before\nnew\r\nvalue\nafter\r\n");
    }

    #[test]
    fn maps_unicode_matches_back_to_original_bytes() {
        let edited = apply_edits("甲\r\n乙\n丙", &[replacement("乙", "新")]).unwrap();

        assert_eq!(edited, "甲\r\n新\n丙");
    }

    #[tokio::test]
    async fn concurrent_edits_keep_both_changes_across_workspaces() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("shared.txt"), "first second").unwrap();
        let first = Workspace::new(root.path()).unwrap();
        let second = Workspace::new(root.path()).unwrap();
        let edit = |old: &str, new: &str| {
            vec![Replacement {
                old_text: old.into(),
                new_text: new.into(),
            }]
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let (a, b) = tokio::join!(
            edit_file(
                &first,
                "shared.txt",
                edit("first", "FIRST"),
                CancellationToken::new(),
                deadline
            ),
            edit_file(
                &second,
                "shared.txt",
                edit("second", "SECOND"),
                CancellationToken::new(),
                deadline
            ),
        );
        a.unwrap();
        b.unwrap();
        assert_eq!(
            std::fs::read_to_string(root.path().join("shared.txt")).unwrap(),
            "FIRST SECOND"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn edits_symlink_target_without_replacing_link() {
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(root.path()).unwrap();
        let target = root.path().join("target.txt");
        let link = root.path().join("link.txt");
        std::fs::write(&target, "old").unwrap();
        std::os::unix::fs::symlink("target.txt", &link).unwrap();
        let result = edit_file(
            &workspace,
            "link.txt",
            vec![Replacement {
                old_text: "old".into(),
                new_text: "new".into(),
            }],
            CancellationToken::new(),
            Instant::now() + Duration::from_secs(10),
        )
        .await
        .unwrap();
        assert_eq!(result, link);
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(target).unwrap(), "new");
    }

    #[tokio::test]
    async fn edits_files_through_the_workspace_capability() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("input.txt"), "one\r\ntwo\r\n").unwrap();

        let result = edit_file(
            &Workspace::new(root.path()).unwrap(),
            "input.txt",
            vec![replacement("one\ntwo", "three")],
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap();

        assert_eq!(result, root.path().join("input.txt"));
        assert_eq!(
            std::fs::read_to_string(root.path().join("input.txt")).unwrap(),
            "three\r\n"
        );
    }

    #[tokio::test]
    async fn large_edits_succeed() {
        let root = tempfile::tempdir().unwrap();
        let content = format!("needle\n{}", "x".repeat(64 * 1024));
        std::fs::write(root.path().join("large.txt"), content).unwrap();

        let result = edit_file(
            &Workspace::new(root.path()).unwrap(),
            "large.txt",
            vec![replacement("needle", "changed")],
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap();

        assert_eq!(result, root.path().join("large.txt"));
        assert!(std::fs::read_to_string(root.path().join("large.txt"))
            .unwrap()
            .starts_with("changed\n"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn preserves_file_permissions_during_atomic_replace() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("script.sh");
        std::fs::write(&path, "echo old\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750)).unwrap();

        edit_file(
            &Workspace::new(root.path()).unwrap(),
            "script.sh",
            vec![replacement("old", "new")],
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap();

        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o750
        );
    }

    #[tokio::test]
    async fn cancelled_edit_does_not_replace_the_file() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("input.txt"), "old\n").unwrap();
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        let error = edit_file(
            &Workspace::new(root.path()).unwrap(),
            "input.txt",
            vec![replacement("old", "new")],
            cancellation,
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap_err();

        assert!(matches!(error, ToolError::Cancelled));
        assert_eq!(
            std::fs::read_to_string(root.path().join("input.txt")).unwrap(),
            "old\n"
        );
    }

    #[tokio::test]
    async fn missing_file_error_omits_the_full_path() {
        let root = tempfile::tempdir().unwrap();
        let requested = "missing/input.txt";

        let error = edit_file(
            &Workspace::new(root.path()).unwrap(),
            requested,
            vec![replacement("old", "new")],
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap_err();

        let full_path = root.path().join(requested);
        assert!(matches!(
            error,
            ToolError::Execution(message)
                if message.starts_with("cannot open file:")
                    && !message.contains(&full_path.display().to_string())
                    && !message.contains(requested)
        ));
    }

    #[tokio::test]
    async fn edits_files_outside_the_workspace() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let file_path = outside.path().join("outside.txt");
        std::fs::write(&file_path, "one\r\ntwo\r\n").unwrap();

        let result = edit_file(
            &Workspace::new(root.path()).unwrap(),
            file_path.to_str().unwrap(),
            vec![replacement("one\ntwo", "three")],
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap();

        assert_eq!(result, file_path);
        assert_eq!(std::fs::read_to_string(&file_path).unwrap(), "three\r\n");
    }
}
