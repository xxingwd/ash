//! First-seen copies for paths the private git snapshot does not cover.

use super::{
    path, FileChangeStats, FileChangeStatus, StoredFileChange, FILE_COPY_LIMIT, GIT_TIMEOUT,
    LINE_DIFF_DEADLINE, PATCH_LIMIT,
};
use ash_core::CancellationToken;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::{Path, PathBuf},
    time::Instant,
};

#[derive(Clone, Debug)]
pub(super) enum SavedCopy {
    Absent,
    Unreadable,
    Text(PathBuf),
    Binary(PathBuf),
    Oversized([u8; 32]),
}

#[derive(PartialEq, Eq)]
enum FileBytes {
    Absent,
    Unreadable,
    Text(String),
    Binary(Vec<u8>),
    Oversized([u8; 32]),
}

impl SavedCopy {
    /// A missing copy file is empty content, not an unreadable baseline.
    fn load(self) -> FileBytes {
        match self {
            Self::Absent => FileBytes::Absent,
            Self::Unreadable => FileBytes::Unreadable,
            Self::Oversized(hash) => FileBytes::Oversized(hash),
            Self::Text(path) => FileBytes::Text(std::fs::read_to_string(path).unwrap_or_default()),
            Self::Binary(path) => FileBytes::Binary(std::fs::read(path).unwrap_or_default()),
        }
    }
}

pub(super) fn save_copy(
    path: &Path,
    copies: &Path,
    cancellation: &CancellationToken,
    deadline: Instant,
) -> SavedCopy {
    match read_file(path, cancellation, deadline) {
        FileBytes::Absent => SavedCopy::Absent,
        FileBytes::Unreadable => SavedCopy::Unreadable,
        FileBytes::Oversized(hash) => SavedCopy::Oversized(hash),
        FileBytes::Text(text) => {
            write_copy(copies, text.as_bytes()).map_or(SavedCopy::Unreadable, SavedCopy::Text)
        }
        FileBytes::Binary(bytes) => {
            write_copy(copies, &bytes).map_or(SavedCopy::Unreadable, SavedCopy::Binary)
        }
    }
}

pub(super) fn diff_uncovered_copies(
    project: &Path,
    copies: BTreeMap<PathBuf, SavedCopy>,
    covered: &BTreeSet<String>,
    cancellation: &CancellationToken,
) -> Vec<StoredFileChange> {
    let deadline = Instant::now() + GIT_TIMEOUT;
    copies
        .into_iter()
        .filter_map(|(path, saved)| {
            let display = path::display_path(project, &path);
            // Numstat already recorded this path; do not add the copy diff again.
            if covered.contains(&display) {
                return None;
            }
            diff_saved_copy(&path, &display, saved, cancellation, deadline)
        })
        .collect()
}

fn diff_saved_copy(
    path: &Path,
    display: &str,
    saved: SavedCopy,
    cancellation: &CancellationToken,
    deadline: Instant,
) -> Option<StoredFileChange> {
    if display.is_empty() {
        return None;
    }
    let before = saved.load();
    let after = read_file(path, cancellation, deadline);
    if before == after
        || matches!(before, FileBytes::Unreadable)
        || matches!(after, FileBytes::Unreadable)
    {
        return None;
    }
    let status = match (&before, &after) {
        (FileBytes::Absent, _) => FileChangeStatus::Added,
        (_, FileBytes::Absent) => FileChangeStatus::Deleted,
        _ => FileChangeStatus::Modified,
    };
    if let (Some(before), Some(after)) = (text_body(&before), text_body(&after)) {
        return text_diff(display, status, before, after);
    }
    let stats =
        if matches!(before, FileBytes::Oversized(_)) || matches!(after, FileBytes::Oversized(_)) {
            FileChangeStats::Oversized
        } else {
            FileChangeStats::Binary
        };
    Some(marked(display, status, stats))
}

fn text_body(content: &FileBytes) -> Option<&str> {
    match content {
        FileBytes::Absent => Some(""),
        FileBytes::Text(text) => Some(text),
        FileBytes::Unreadable | FileBytes::Binary(_) | FileBytes::Oversized(_) => None,
    }
}

fn marked(path: &str, status: FileChangeStatus, stats: FileChangeStats) -> StoredFileChange {
    StoredFileChange::record(path, None, status, stats, None)
}

fn text_diff(
    path: &str,
    status: FileChangeStatus,
    before: &str,
    after: &str,
) -> Option<StoredFileChange> {
    let deadline = Instant::now() + LINE_DIFF_DEADLINE;
    let diff = similar::TextDiff::configure()
        .deadline(deadline)
        .diff_lines(before, after);
    if Instant::now() >= deadline {
        return Some(marked(path, status, FileChangeStats::Unavailable));
    }
    let mut added = 0u64;
    let mut deleted = 0u64;
    for change in diff.iter_all_changes() {
        match change.tag() {
            similar::ChangeTag::Insert => added += 1,
            similar::ChangeTag::Delete => deleted += 1,
            similar::ChangeTag::Equal => {}
        }
    }
    let patch = diff
        .unified_diff()
        .header(&format!("a/{path}"), &format!("b/{path}"))
        .to_string();
    let patch = (patch.len() <= PATCH_LIMIT)
        .then_some(patch)
        .filter(|text| !text.is_empty());
    Some(StoredFileChange::record(
        path,
        None,
        status,
        FileChangeStats::Lines { added, deleted },
        patch,
    ))
}

fn read_file(path: &Path, cancellation: &CancellationToken, deadline: Instant) -> FileBytes {
    match std::fs::metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return FileBytes::Absent,
        Err(_) => return FileBytes::Unreadable,
        Ok(_) => {}
    }
    let Ok(mut file) = ash_tools::open_regular(path, "snapshot", cancellation, deadline) else {
        return FileBytes::Unreadable;
    };
    let mut buffered = Vec::new();
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut chunk = [0; 8192];
    loop {
        if cancellation.is_cancelled() || Instant::now() >= deadline {
            return FileBytes::Unreadable;
        }
        let read = match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => count,
            Err(_) => return FileBytes::Unreadable,
        };
        hasher.update(&chunk[..read]);
        if size < FILE_COPY_LIMIT {
            let room = (FILE_COPY_LIMIT - size) as usize;
            buffered.extend_from_slice(&chunk[..read.min(room)]);
        }
        size += read as u64;
    }
    if size > FILE_COPY_LIMIT {
        return FileBytes::Oversized(hasher.finalize().into());
    }
    if buffered.contains(&0) {
        return FileBytes::Binary(buffered);
    }
    match String::from_utf8(buffered) {
        Ok(text) => FileBytes::Text(text),
        Err(error) => FileBytes::Binary(error.into_bytes()),
    }
}

fn write_copy(dir: &Path, bytes: &[u8]) -> Option<PathBuf> {
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join(unique_copy_name());
    std::fs::write(&path, bytes).ok()?;
    Some(path)
}

fn unique_copy_name() -> String {
    // MessageId is a UUID; reuse it as a unique scratch filename.
    ash_core::MessageId::new().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save_copy(path: &Path, copies: &Path) -> SavedCopy {
        super::save_copy(
            path,
            copies,
            &CancellationToken::new(),
            Instant::now() + GIT_TIMEOUT,
        )
    }

    fn read_file(path: &Path) -> FileBytes {
        super::read_file(
            path,
            &CancellationToken::new(),
            Instant::now() + GIT_TIMEOUT,
        )
    }

    fn diff_saved_copy(path: &Path, display: &str, saved: SavedCopy) -> Option<StoredFileChange> {
        super::diff_saved_copy(
            path,
            display,
            saved,
            &CancellationToken::new(),
            Instant::now() + GIT_TIMEOUT,
        )
    }

    #[cfg(unix)]
    #[test]
    fn special_files_are_not_opened_and_regular_symlinks_remain_readable() {
        let root = tempfile::tempdir().unwrap();
        let fifo = root.path().join("pipe");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        assert!(matches!(read_file(&fifo), FileBytes::Unreadable));
        assert!(matches!(read_file(root.path()), FileBytes::Unreadable));
        #[cfg(target_os = "linux")]
        assert!(matches!(
            read_file(Path::new("/dev/zero")),
            FileBytes::Unreadable
        ));
        let target = root.path().join("target");
        let link = root.path().join("link");
        std::fs::write(&target, "hello").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(matches!(read_file(&link), FileBytes::Text(text) if text == "hello"));
    }

    #[test]
    fn cancelled_or_expired_reads_are_omitted() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        std::fs::write(&path, "hello").unwrap();
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert!(matches!(
            super::read_file(&path, &cancelled, Instant::now() + GIT_TIMEOUT),
            FileBytes::Unreadable
        ));
        assert!(matches!(
            super::read_file(&path, &CancellationToken::new(), Instant::now()),
            FileBytes::Unreadable
        ));
    }

    #[test]
    fn oversized_copy_has_no_line_counts_and_an_unchanged_hash_is_omitted() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("big.bin");
        std::fs::write(&path, vec![b'a'; FILE_COPY_LIMIT as usize + 1]).unwrap();
        let FileBytes::Oversized(hash) = read_file(&path) else {
            panic!("expected an oversized hash");
        };
        assert!(diff_saved_copy(&path, "big.bin", SavedCopy::Oversized(hash)).is_none());
        let changed = diff_saved_copy(&path, "big.bin", SavedCopy::Oversized([0; 32])).unwrap();
        assert_eq!(changed.summary.stats, FileChangeStats::Oversized);
        assert!(changed.patch.is_none());
    }

    #[test]
    fn text_replaced_by_binary_is_binary_without_line_counts() {
        let root = tempfile::tempdir().unwrap();
        let copies = root.path().join("copies");
        let path = root.path().join("file.txt");
        std::fs::write(&path, "hello\n").unwrap();
        let saved = save_copy(&path, &copies);
        std::fs::write(&path, b"a\0b").unwrap();
        let change = diff_saved_copy(&path, "file.txt", saved).unwrap();
        assert_eq!(change.summary.stats, FileChangeStats::Binary);
        assert_eq!(change.summary.status, FileChangeStatus::Modified);
        assert!(change.patch.is_none());
    }

    #[test]
    fn empty_text_existence_transitions_are_recorded() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("empty.txt");
        let copies = root.path().join("copies");

        std::fs::write(&path, "").unwrap();
        let added = diff_saved_copy(&path, "empty.txt", SavedCopy::Absent).unwrap();
        assert_eq!(added.summary.status, FileChangeStatus::Added);
        assert_eq!(added.summary.stats.lines(), Some((0, 0)));

        let saved = save_copy(&path, &copies);
        std::fs::remove_file(&path).unwrap();
        let deleted = diff_saved_copy(&path, "empty.txt", saved).unwrap();
        assert_eq!(deleted.summary.status, FileChangeStatus::Deleted);
        assert_eq!(deleted.summary.stats.lines(), Some((0, 0)));
    }

    #[test]
    fn unchanged_text_copy_is_omitted_and_an_edit_keeps_line_counts() {
        let root = tempfile::tempdir().unwrap();
        let copies = root.path().join("copies");
        let path = root.path().join("note.txt");
        std::fs::write(&path, "alpha\n").unwrap();
        let saved = save_copy(&path, &copies);
        assert!(diff_saved_copy(&path, "note.txt", saved).is_none());
        std::fs::write(&path, "alpha\n").unwrap();
        let saved = save_copy(&path, &copies);
        std::fs::write(&path, "alpha\nbeta\n").unwrap();
        let change = diff_saved_copy(&path, "note.txt", saved).unwrap();
        assert_eq!(change.summary.status, FileChangeStatus::Modified);
        assert_eq!(
            change.summary.stats,
            FileChangeStats::Lines {
                added: 1,
                deleted: 0
            }
        );
    }
}
