use std::{borrow::Cow, ops::Range, path::PathBuf, sync::Arc, time::Instant};

use ash_core::{define_tool_with_options, CancellationToken, Tool, ToolError, ToolOutput};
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
    /// File path, relative to the current directory or absolute
    path: String,
    /// Non-overlapping replacements matched against the original file, not incrementally.
    /// Merge overlapping changes into one replacement.
    edits: Vec<Replacement>,
}

struct EditMatch {
    range: Range<usize>,
    edit_index: usize,
}

pub fn tool(working_dir: Arc<Workspace>) -> Result<Arc<dyn Tool>, ToolError> {
    define_tool_with_options(
        "edit",
        "Edit one existing regular UTF-8 file using exact text replacements. Read the file first. Do not run an edit concurrently with other reads or writes of the same file. If any replacement fails, no changes are written; reread before retrying.",
        ash_core::ToolOptions::with_preview(preview),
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
                    result.0.display()
                );
                let mut output = ToolOutput::from(text);
                output.changes = result.1;
                output.receipt = result.2.and_then(|path| path.to_str().map(|path| ash_core::ToolResource::Edit { path: path.into() })).map(Box::new);
                Ok(output)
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
) -> Result<(PathBuf, Option<ash_core::LineChanges>, Option<PathBuf>), ToolError> {
    let requested = requested.to_string();
    let path = workspace.path(&requested);
    crate::path::run_file_mutation(cancellation, deadline, move |cancellation, deadline| {
        let reported_path = path.full_path().to_path_buf();
        let path = path
            .write_target()
            .map_err(|error| ToolError::Execution(format!("cannot edit file: {error}")))?;
        let mut file = path.open_regular("open", &cancellation, deadline)?;

        let permissions = file
            .metadata()
            .map_err(|error| ToolError::Execution(format!("cannot inspect file: {error}")))?
            .permissions();
        let raw = crate::path::read_all(&mut file, &cancellation, deadline)?;
        let original = String::from_utf8(raw).map_err(|error| {
            ToolError::Execution(format!("cannot read file: {}", error.utf8_error()))
        })?;
        let content = apply_edits(&original, &edits)?;

        if original == content {
            return Err(ToolError::Execution(
                "edits did not change the resulting file".to_string(),
            ));
        }
        let stats_deadline = deadline.min(Instant::now() + std::time::Duration::from_millis(100));
        let diff = similar::TextDiff::configure()
            .deadline(stats_deadline)
            .diff_lines(original.as_str(), content.as_str());
        let mut changes = ash_core::LineChanges {
            additions: 0,
            deletions: 0,
        };
        for change in diff.iter_all_changes() {
            match change.tag() {
                similar::ChangeTag::Insert => changes.additions += 1,
                similar::ChangeTag::Delete => changes.deletions += 1,
                similar::ChangeTag::Equal => {}
            }
        }
        // A deadline may make the diff conservative. Omit such counts instead of presenting
        // estimates, and keep presentation work from delaying other file mutations.
        let changes = (Instant::now() < stats_deadline).then_some(changes);
        let destination = path.atomic_write(
            content.as_bytes(),
            Some(permissions),
            &cancellation,
            deadline,
        )?;
        Ok((reported_path, changes, destination))
    })
    .await
}

fn normalize_newlines(text: &str) -> Cow<'_, str> {
    if text.contains('\r') {
        Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

fn apply_edits(content: &str, edits: &[Replacement]) -> Result<String, ToolError> {
    if edits.is_empty() {
        return Err(ToolError::Execution(
            "edits must contain at least one replacement".into(),
        ));
    }

    let (bom, content) = content
        .strip_prefix('\u{feff}')
        .map_or(("", content), |content| ("\u{feff}", content));
    let normalized = normalize_newlines(content);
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
        let mut occurrences = normalized.match_indices(old_text.as_ref());
        let (start, _) = occurrences
            .next()
            .ok_or_else(|| ToolError::Execution(format!("edits[{index}].oldText was not found")))?;
        let count = 1 + occurrences.count();
        if count > 1 {
            return Err(ToolError::Execution(format!(
                "edits[{index}].oldText matches {} locations; include more context",
                count
            )));
        }
        matches.push(EditMatch {
            range: start..start + old_text.len(),
            edit_index: index,
        });
    }
    drop(normalized);

    matches.sort_unstable_by_key(|matched| matched.range.start);
    if matches
        .windows(2)
        .any(|pair| pair[1].range.start < pair[0].range.end)
    {
        return Err(ToolError::Execution(
            "edits contain overlapping oldText regions; merge them into one replacement".into(),
        ));
    }

    restore_offsets(content, &mut matches);
    let mut result = String::with_capacity(bom.len() + content.len());
    result.push_str(bom);
    let mut cursor = 0;
    for EditMatch { range, edit_index } in matches {
        result.push_str(&content[cursor..range.start]);
        let line_ending = replacement_line_ending(content, range.start, range.end);
        let replacement = normalize_newlines(&edits[edit_index].new_text);
        if line_ending == "\n" {
            result.push_str(&replacement);
        } else {
            result.push_str(&replacement.replace('\n', line_ending));
        }
        cursor = range.end;
    }
    result.push_str(&content[cursor..]);
    Ok(result)
}

fn restore_offsets(content: &str, matches: &mut [EditMatch]) {
    let mut crlf_positions = content
        .match_indices("\r\n")
        .enumerate()
        .map(|(removed, (offset, _))| offset - removed)
        .peekable();
    let mut removed = 0;
    // Match boundaries are sorted. Count collapsed CRLF bytes only up to each
    // boundary instead of storing an original offset for every file byte.
    for matched in matches {
        for offset in [&mut matched.range.start, &mut matched.range.end] {
            while crlf_positions
                .peek()
                .is_some_and(|position| *position < *offset)
            {
                crlf_positions.next();
                removed += 1;
            }
            *offset += removed;
        }
    }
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

fn preview(input: &serde_json::Value) -> ash_core::ToolPreview {
    let path = input["path"].as_str().unwrap_or_default();
    let mut preview = ash_core::ToolPreview::text(path);
    if !path.is_empty() {
        preview.resource = Some(ash_core::ToolResource::Edit { path: path.into() });
    }
    preview
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn reports_actual_changed_lines_once_after_a_successful_write() {
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(root.path()).unwrap();
        let tool = tool(workspace).unwrap();
        for (before, edits, expected) in [
            (
                "context\nold\nend\n",
                serde_json::json!([{"oldText":"old","newText":"new\nextra"}]),
                ash_core::LineChanges {
                    additions: 2,
                    deletions: 1,
                },
            ),
            (
                "first second",
                serde_json::json!([{"oldText":"first","newText":"one"},{"oldText":"second","newText":"two"}]),
                ash_core::LineChanges {
                    additions: 1,
                    deletions: 1,
                },
            ),
            (
                "same\r\nold",
                serde_json::json!([{"oldText":"old","newText":"new"}]),
                ash_core::LineChanges {
                    additions: 1,
                    deletions: 1,
                },
            ),
        ] {
            std::fs::write(root.path().join("stats.txt"), before).unwrap();
            let args = serde_json::json!({"path":"stats.txt","edits":edits});
            let mut preview = tool.preview(&args);
            assert!(preview.changes.is_none());
            let output = tool
                .execute(
                    ash_core::ToolContext {
                        session_id: ash_core::SessionId::new(),
                        turn_id: ash_core::TurnId::new(),
                        part_id: ash_core::PartId::new(),
                        cancellation: CancellationToken::new(),
                        deadline: Some(Instant::now() + Duration::from_secs(30)),
                    },
                    args,
                )
                .await
                .unwrap();
            tool.finish_preview(&mut preview, &output);
            assert_eq!(preview.changes, Some(expected));
            assert_eq!(
                preview.summary(),
                format!(
                    "stats.txt · +{} −{}",
                    expected.additions, expected.deletions
                )
            );
            assert!(matches!(
                preview.resource,
                Some(ash_core::ToolResource::Edit { .. })
            ));
        }
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_fifo_and_releases_the_write_lock() {
        let root = tempfile::tempdir().unwrap();
        let fifo = root.path().join("pipe");
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &fifo,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
            0,
        )
        .unwrap();
        let workspace = Workspace::new(root.path()).unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            edit_file(
                &workspace,
                "pipe",
                vec![replacement("a", "b")],
                CancellationToken::new(),
                Instant::now() + Duration::from_secs(30),
            ),
        )
        .await;
        // Release a blocking FIFO open if this regression ever returns.
        if result.is_err() {
            use std::os::unix::fs::OpenOptionsExt;
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
                .open(&fifo);
        }
        assert!(
            matches!(result.unwrap(), Err(ToolError::Execution(message)) if message.contains("not a regular file"))
        );
        let write = crate::write::tool(workspace).unwrap();
        let context = ash_core::ToolContext {
            session_id: ash_core::SessionId::new(),
            turn_id: ash_core::TurnId::new(),
            part_id: ash_core::PartId::new(),
            cancellation: CancellationToken::new(),
            deadline: Some(Instant::now() + Duration::from_secs(30)),
        };
        context
            .run(write.execute(
                context.clone(),
                serde_json::json!({"path":"ordinary", "content":"ok"}),
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.path().join("ordinary")).unwrap(),
            "ok"
        );
    }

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

    #[test]
    fn applies_adjacent_edits_in_any_order_with_mixed_line_endings() {
        let edited = apply_edits(
            "甲\r\n乙\r\n丙\r丁\n尾",
            &[
                replacement("丁\n", "四\n"),
                replacement("乙\n", "二\n"),
                replacement("丙\n", "三\n"),
                replacement("甲\n", "一\n"),
            ],
        )
        .unwrap();

        assert_eq!(edited, "一\r\n二\r\n三\r四\n尾");
    }

    #[test]
    fn preserves_bom_when_replacing_the_first_and_last_blocks() {
        let edited = apply_edits(
            "\u{feff}甲\r\n乙\r\n丙",
            &[replacement("丙", ""), replacement("甲\n", "首\n")],
        )
        .unwrap();

        assert_eq!(edited, "\u{feff}首\r\n乙\r\n");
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
        assert_eq!(result.0, link);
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

        assert_eq!(result.0, root.path().join("input.txt"));
        assert_eq!(
            std::fs::read_to_string(root.path().join("input.txt")).unwrap(),
            "three\r\n"
        );
    }

    #[tokio::test]
    async fn large_edits_succeed() {
        let root = tempfile::tempdir().unwrap();
        let content = format!("needle\n{}", "x".repeat(10 * 1024 * 1024));
        std::fs::write(root.path().join("large.txt"), &content).unwrap();

        let result = edit_file(
            &Workspace::new(root.path()).unwrap(),
            "large.txt",
            vec![replacement("needle", "changed")],
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap();

        assert_eq!(result.0, root.path().join("large.txt"));
        let edited = std::fs::read_to_string(root.path().join("large.txt")).unwrap();
        assert_eq!(edited, format!("changed\n{}", &content[7..]));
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

        assert_eq!(result.0, file_path);
        assert_eq!(std::fs::read_to_string(&file_path).unwrap(), "three\r\n");
    }
}
