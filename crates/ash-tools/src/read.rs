use std::{
    fmt::Write as _,
    io::{Read, Seek, SeekFrom},
    num::NonZeroUsize,
    path::Path,
    sync::Arc,
    time::Instant,
};

use ash_core::{define_tool_with_options, CancellationToken, Tool, ToolError, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::path::Workspace;
use crate::truncate::{self, DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES};

#[derive(Deserialize, JsonSchema)]
struct ReadArgs {
    /// File path, relative to the current directory or absolute
    path: String,
    /// First line to read (1-indexed)
    offset: Option<NonZeroUsize>,
    /// Maximum number of lines to read
    limit: Option<NonZeroUsize>,
    /// Inclusive, zero-based start of a UTF-8 byte range. Requires end_byte.
    start_byte: Option<u64>,
    /// Exclusive end of the range. Do not combine byte ranges with offset/limit.
    end_byte: Option<u64>,
}

enum Selection {
    Lines {
        offset: Option<usize>,
        limit: Option<usize>,
    },
    Bytes {
        start: u64,
        len: usize,
    },
}

impl ReadArgs {
    fn selection(&self) -> Result<Selection, ToolError> {
        match (self.start_byte, self.end_byte) {
            (None, None) => Ok(Selection::Lines {
                offset: self.offset.map(NonZeroUsize::get),
                limit: self.limit.map(NonZeroUsize::get),
            }),
            (Some(start), Some(end)) if self.offset.is_none() && self.limit.is_none() => {
                let len = end
                    .checked_sub(start)
                    .filter(|&n| n <= DEFAULT_MAX_BYTES as u64)
                    .ok_or_else(|| {
                        ToolError::Execution(format!(
                            "expected start_byte <= end_byte and at most {DEFAULT_MAX_BYTES} bytes"
                        ))
                    })?;
                Ok(Selection::Bytes {
                    start,
                    len: len as usize,
                })
            }
            _ => Err(ToolError::Execution(
                "provide both start_byte and end_byte without offset or limit".into(),
            )),
        }
    }
}

struct TextReadState {
    offset: usize,
    end: usize,
    line: usize,
    saw_input: bool,
    ends_with_line_break: bool,
    current: Vec<u8>,
    selected: Vec<u8>,
    output_lines: usize,
    byte_limit: bool,
    has_more: bool,
}

impl TextReadState {
    fn new(offset: usize, end: usize) -> Self {
        Self {
            offset,
            end,
            line: 1,
            saw_input: false,
            ends_with_line_break: false,
            current: Vec::new(),
            selected: Vec::with_capacity(DEFAULT_MAX_BYTES.min(8 * 1024)),
            output_lines: 0,
            byte_limit: false,
            has_more: false,
        }
    }

    const fn accepts_current_line(&self) -> bool {
        self.line >= self.offset && self.line < self.end && !self.byte_limit
    }

    fn push(&mut self, byte: u8) {
        self.saw_input = true;
        self.ends_with_line_break = false;
        if self.line >= self.end {
            self.has_more = true;
            return;
        }
        if !self.accepts_current_line() {
            return;
        }
        self.current.push(byte);
        if self.selected.len() + usize::from(self.output_lines > 0) + self.current.len()
            > DEFAULT_MAX_BYTES
        {
            self.byte_limit = true;
            self.has_more = true;
        }
    }

    fn finish_line(&mut self) {
        let mut current = std::mem::take(&mut self.current);
        if !self.accepts_current_line() {
            return;
        }
        let separator = usize::from(self.output_lines > 0);
        if self
            .selected
            .len()
            .saturating_add(separator)
            .saturating_add(current.len())
            > DEFAULT_MAX_BYTES
        {
            self.byte_limit = true;
            self.has_more = true;
            return;
        }
        if separator != 0 {
            self.selected.push(b'\n');
        }
        self.selected.append(&mut current);
        self.output_lines = self.output_lines.saturating_add(1);
    }

    fn next_line(&mut self) {
        if self.line >= self.end {
            self.has_more = true;
            return;
        }
        self.finish_line();
        self.saw_input = true;
        self.ends_with_line_break = true;
        self.line = self.line.saturating_add(1);
    }

    fn finish_file(&mut self) {
        if self.ends_with_line_break {
            // Preserve the trailing newline when it fits, without inventing a line.
            if self.accepts_current_line()
                && self.output_lines > 0
                && self.selected.len() < DEFAULT_MAX_BYTES
            {
                self.selected.push(b'\n');
            }
        } else if self.saw_input {
            self.finish_line();
        }
    }

    fn total_lines(&self) -> usize {
        if self.saw_input {
            self.line
                .saturating_sub(usize::from(self.ends_with_line_break))
        } else {
            0
        }
    }
}

pub fn tool(working_dir: Arc<Workspace>) -> Result<Arc<dyn Tool>, ToolError> {
    define_tool_with_options(
        "read",
        "Read a regular text file or image; directories, devices, and FIFOs are rejected. Text is truncated to 2000 lines or 50KB; use offset and limit to continue. For command logs or long lines use [start_byte, end_byte) for up to 51200 UTF-8 bytes. Images are resized to 2000px / 5MB. Supported images: jpg, png, gif, webp, and bmp.",
        ash_core::ToolOptions::with_preview(preview),
        move |ctx, args: ReadArgs| {
            let working_dir = Arc::clone(&working_dir);
            let deadline = ctx.require_deadline();
            let cancellation = ctx.cancellation;
            async move {
                let deadline = deadline?;
                read_file(
                    &working_dir,
                    &args.path,
                    args.selection()?,
                    cancellation,
                    deadline,
                )
                .await
            }
        },
    )
}

async fn read_file(
    workspace: &Workspace,
    requested: &str,
    selection: Selection,
    cancellation: CancellationToken,
    deadline: Instant,
) -> Result<ToolOutput, ToolError> {
    let requested = requested.to_string();
    let path = workspace.path(&requested);
    crate::path::run_tool_blocking(cancellation, deadline, move |cancellation, deadline| {
        let mut file = path.open_regular("read", &cancellation, deadline)?;
        let (offset, limit) = match selection {
            Selection::Lines { offset, limit } => (offset, limit),
            Selection::Bytes { .. } => (None, None),
        };
        let mut output = if let Selection::Bytes { start, len } = selection {
            let mut bytes = vec![0; len];
            let failure =
                |e: std::io::Error| ToolError::Execution(format!("cannot read byte range: {e}"));
            if start > file.metadata().map_err(failure)?.len() {
                return Err(ToolError::Execution(
                    "start_byte is beyond end of file".into(),
                ));
            }
            file.seek(SeekFrom::Start(start)).map_err(failure)?;
            file.read_exact(&mut bytes).map_err(failure)?;
            crate::path::ensure_running(&cancellation, deadline)?;
            String::from_utf8(bytes)
                .map_err(|e| {
                    ToolError::Execution(format!(
                        "range must contain complete UTF-8 characters: {e}"
                    ))
                })?
                .into()
        } else if let Some(media_type) = image_media_type(path.full_path()) {
            let bytes = crate::path::read_limited(
                &mut file,
                crate::image::MAX_IMAGE_INGEST_BYTES,
                &cancellation,
                deadline,
            )?;
            crate::image::tool_output(media_type, bytes)?
        } else {
            render_reader(file, offset, limit, &cancellation, deadline)?.into()
        };
        output.receipt = path
            .full_path()
            .to_str()
            .map(|path| ash_core::ToolResource::File {
                path: path.into(),
                line: offset.map(|n| n as u64),
                limit: limit.map(|n| n as u64),
                read: true,
            })
            .map(Box::new);
        Ok(output)
    })
    .await
}

fn image_media_type(path: &Path) -> Option<&'static str> {
    match path
        .extension()
        .and_then(|extension| extension.to_str())?
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        _ => None,
    }
}

fn preview(input: &serde_json::Value) -> ash_core::ToolPreview {
    let path = input["path"].as_str().unwrap_or_default();
    if path.is_empty() {
        return ash_core::ToolPreview::default();
    }
    let line = input["offset"].as_u64().filter(|&n| n > 0);
    let limit = input["limit"].as_u64().filter(|&n| n > 0);
    let description = match (line, limit) {
        (_, Some(count)) => {
            let start = line.unwrap_or(1);
            let end = start.saturating_add(count - 1);
            ash_core::ToolPreview::with_suffix(path, &format!(":{start}–{end}"))
        }
        (Some(start), None) => ash_core::ToolPreview::with_suffix(path, &format!(":{start}")),
        (None, None) => ash_core::ToolPreview::text(path).description,
    };
    ash_core::ToolPreview {
        description,
        resource: Some(ash_core::ToolResource::File {
            path: path.into(),
            line,
            limit,
            read: true,
        }),
        ..Default::default()
    }
}

#[cfg(test)]
fn render_text(
    content: &str,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<String, ToolError> {
    render_reader(
        std::io::Cursor::new(content),
        offset,
        limit,
        &CancellationToken::new(),
        Instant::now() + std::time::Duration::from_mins(1),
    )
}

fn render_reader(
    mut reader: impl Read,
    offset: Option<usize>,
    limit: Option<usize>,
    cancellation: &CancellationToken,
    deadline: Instant,
) -> Result<String, ToolError> {
    crate::path::ensure_running(cancellation, deadline)?;
    let offset = offset.unwrap_or(1);
    let requested_lines = limit.unwrap_or(usize::MAX).min(DEFAULT_MAX_LINES);
    let end = offset.saturating_add(requested_lines);
    let mut state = TextReadState::new(offset, end);
    let mut skip_lf = false;
    let mut buffer = [0_u8; 8 * 1024];

    'reading: loop {
        crate::path::ensure_running(cancellation, deadline)?;
        let count = reader
            .read(&mut buffer)
            .map_err(|error| ToolError::Execution(format!("cannot read file: {error}")))?;
        if count == 0 {
            state.finish_file();
            break;
        }
        for &byte in &buffer[..count] {
            if skip_lf {
                skip_lf = false;
                if byte == b'\n' {
                    continue;
                }
            }
            if matches!(byte, b'\n' | b'\r') {
                state.next_line();
                skip_lf = byte == b'\r';
            } else {
                state.push(byte);
            }
            if state.has_more {
                break 'reading;
            }
        }
    }
    crate::path::ensure_running(cancellation, deadline)?;

    let total_lines = state.total_lines();
    if offset > total_lines.max(1) {
        return Err(ToolError::Execution(format!(
            "offset {offset} is beyond end of file ({total_lines} lines total)"
        )));
    }
    if state.output_lines == 0 && state.byte_limit {
        return Ok(format!(
            "[Line {offset} exceeds the {} read limit. Use start_byte and end_byte to inspect a byte range.]",
            truncate::format_size(DEFAULT_MAX_BYTES)
        ));
    }

    let mut output = String::from_utf8_lossy(&state.selected).into_owned();
    let last_line = offset + state.output_lines.saturating_sub(1);
    if state.has_more {
        let next_offset = last_line + 1;
        let reason = match state.byte_limit {
            true => format!("{} limit", truncate::format_size(DEFAULT_MAX_BYTES)),
            _ if limit.is_none_or(|limit| limit > DEFAULT_MAX_LINES) => {
                format!("{DEFAULT_MAX_LINES} line limit")
            }
            _ => "requested line limit".to_string(),
        };
        let _ = write!(
            output,
            "\n\n[Showing lines {offset}-{last_line} ({reason}; more available). Use offset={next_offset} to continue.]"
        );
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::Content;
    use image::GenericImageView;
    use std::time::Duration;

    #[test]
    fn limits_reads_by_lines_and_reports_the_next_offset() {
        let content = (1..=2_001)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let rendered = render_text(&content, None, None).unwrap();

        assert!(rendered.contains("line 2000"));
        assert!(!rendered.contains("line 2001"));
        assert!(rendered.contains("offset=2001"));
    }

    struct BoundedReader {
        remaining: usize,
        byte: u8,
    }

    impl Read for BoundedReader {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            assert!(self.remaining > 0, "read continued past the output limit");
            let count = buffer.len().min(self.remaining);
            buffer[..count].fill(self.byte);
            self.remaining -= count;
            Ok(count)
        }
    }

    #[test]
    fn stops_scanning_after_confirming_more_lines() {
        let rendered = render_reader(
            BoundedReader {
                remaining: 8 * 1024,
                byte: b'\n',
            },
            None,
            None,
            &CancellationToken::new(),
            Instant::now() + Duration::from_secs(1),
        )
        .unwrap();

        assert!(rendered.contains("offset=2001"));
    }

    #[test]
    fn stops_scanning_an_oversized_line() {
        let rendered = render_reader(
            BoundedReader {
                remaining: 7 * 8 * 1024,
                byte: b'x',
            },
            None,
            None,
            &CancellationToken::new(),
            Instant::now() + Duration::from_secs(1),
        )
        .unwrap();

        assert!(rendered.contains("Line 1 exceeds the 50.0KB read limit"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_fifo_without_opening_it() {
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

        let error = tokio::time::timeout(
            Duration::from_secs(1),
            read_file(
                &Workspace::new(root.path()).unwrap(),
                "pipe",
                Selection::Lines {
                    offset: None,
                    limit: None,
                },
                CancellationToken::new(),
                Instant::now() + Duration::from_secs(1),
            ),
        )
        .await
        .unwrap()
        .unwrap_err();

        assert!(error.to_string().contains("not a regular file"));
    }

    #[test]
    fn renders_empty_files_without_a_misleading_tail_message() {
        let rendered = render_text("", None, None).unwrap();
        assert_eq!(rendered, "");
    }

    #[test]
    fn does_not_report_more_when_only_the_trailing_newline_exceeds_the_byte_limit() {
        let line = "x".repeat(DEFAULT_MAX_BYTES);
        for ending in ["", "\n", "\r\n", "\r"] {
            let content = format!("{line}{ending}");
            assert_eq!(render_text(&content, None, None).unwrap(), line);
            assert!(render_text(&content, Some(2), None).is_err());
        }
    }

    #[test]
    fn reports_more_when_a_real_line_exceeds_the_remaining_byte_budget() {
        for next_line in ["x", ""] {
            let content = format!("{}\n{next_line}\n", "x".repeat(DEFAULT_MAX_BYTES));
            let rendered = render_text(&content, None, None).unwrap();
            assert!(rendered.contains("50.0KB limit; more available"));
            assert!(rendered.contains("offset=2"));
            assert!(render_text(&content, Some(2), None).is_ok());
        }
    }

    #[test]
    fn renders_all_empty_lines_without_a_misleading_tail_message() {
        let rendered = render_text("\n\n\n", None, None).unwrap();
        assert_eq!(rendered, "\n\n\n");
    }

    #[test]
    fn keeps_offsets_one_based() {
        let rendered = render_text("one\ntwo\nthree", Some(2), Some(1)).unwrap();

        assert!(rendered.starts_with("two"));
        assert!(rendered.contains("offset=3"));
    }

    #[test]
    fn rejects_offset_after_a_trailing_newline() {
        let error = render_text("one\ntwo\n", Some(3), None).unwrap_err();

        assert!(matches!(
            error,
            ToolError::Execution(message)
                if message == "offset 3 is beyond end of file (2 lines total)"
        ));
    }

    #[test]
    fn does_not_report_a_phantom_line_after_a_trailing_newline() {
        let rendered = render_text("one\ntwo\n", Some(2), Some(1)).unwrap();

        assert_eq!(rendered, "two");
    }

    #[test]
    fn bounds_memory_for_an_oversized_text_line() {
        let content = "x".repeat(DEFAULT_MAX_BYTES * 4);
        let rendered = render_text(&content, None, None).unwrap();

        assert!(rendered.contains("Line 1 exceeds the 50.0KB read limit"));
        assert!(rendered.len() < 256);
    }

    #[test]
    fn recognizes_supported_image_extensions_case_insensitively() {
        assert_eq!(image_media_type(Path::new("image.PNG")), Some("image/png"));
        assert_eq!(image_media_type(Path::new("image.svg")), None);
    }

    fn png_bytes(width: u32, height: u32) -> Vec<u8> {
        use image::{ImageFormat, Rgb, RgbImage};
        use std::io::Cursor;

        let image = RgbImage::from_pixel(width, height, Rgb([0xcc, 0x33, 0x00]));
        let mut bytes = Cursor::new(Vec::new());
        image
            .write_to(&mut bytes, ImageFormat::Png)
            .expect("encode png");
        bytes.into_inner()
    }

    #[tokio::test]
    async fn returns_images_as_attachments() {
        let root = tempfile::tempdir().unwrap();
        let bytes = png_bytes(8, 4);
        tokio::fs::write(root.path().join("image.png"), &bytes)
            .await
            .unwrap();

        let output = read_file(
            &Workspace::new(root.path()).unwrap(),
            "image.png",
            Selection::Lines {
                offset: None,
                limit: None,
            },
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap();

        assert_eq!(output.text, "Read image file [image/png]");
        assert!(matches!(
            output.attachments.as_slice(),
            [Content::Image { media_type, data }]
                if media_type == "image/png" && data.as_ref() == bytes.as_slice()
        ));
    }

    #[tokio::test]
    async fn resizes_oversized_images_before_attaching_them() {
        let root = tempfile::tempdir().unwrap();
        tokio::fs::write(root.path().join("wide.png"), png_bytes(2_400, 800))
            .await
            .unwrap();

        let output = read_file(
            &Workspace::new(root.path()).unwrap(),
            "wide.png",
            Selection::Lines {
                offset: None,
                limit: None,
            },
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap();

        assert!(output
            .text
            .contains("[Image converted from image/png to image/jpeg.]"));
        assert!(output
            .text
            .contains("[Image resized from 2400x800 to 2000x666.]"));
        assert!(matches!(
            output.attachments.as_slice(),
            [Content::Image { media_type, data }]
                if media_type == "image/jpeg"
                    && image::load_from_memory(data).unwrap().dimensions() == (2000, 666)
        ));
    }

    #[tokio::test]
    async fn rejects_images_over_the_ingest_limit() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("huge.png");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len((crate::image::MAX_IMAGE_INGEST_BYTES as u64) + 1)
            .unwrap();

        let error = read_file(
            &Workspace::new(root.path()).unwrap(),
            "huge.png",
            Selection::Lines {
                offset: None,
                limit: None,
            },
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap_err();

        assert!(matches!(
            error,
            ToolError::Execution(message)
                if message.contains("exceeds the 20.0MB read limit")
        ));
    }

    #[tokio::test]
    async fn cancelled_read_does_not_open_the_file() {
        let root = tempfile::tempdir().unwrap();
        tokio::fs::write(root.path().join("notes.txt"), "secret\n")
            .await
            .unwrap();
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        let error = read_file(
            &Workspace::new(root.path()).unwrap(),
            "notes.txt",
            Selection::Lines {
                offset: None,
                limit: None,
            },
            cancellation,
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap_err();

        assert!(matches!(error, ToolError::Cancelled));
    }

    #[tokio::test]
    async fn missing_file_error_omits_the_full_path() {
        let root = tempfile::tempdir().unwrap();
        let requested = "missing/go.mod";

        let error = read_file(
            &Workspace::new(root.path()).unwrap(),
            requested,
            Selection::Lines {
                offset: None,
                limit: None,
            },
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap_err();

        let full_path = root.path().join(requested);
        assert!(matches!(
            error,
            ToolError::Execution(message)
                if message.starts_with("cannot read file:")
                    && !message.contains(&full_path.display().to_string())
                    && !message.contains(requested)
        ));
    }

    #[tokio::test]
    async fn reads_file_outside_the_workspace() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let file_path = outside.path().join("outside.txt");
        tokio::fs::write(&file_path, "outside content\n")
            .await
            .unwrap();

        let output = read_file(
            &Workspace::new(root.path()).unwrap(),
            file_path.to_str().unwrap(),
            Selection::Lines {
                offset: None,
                limit: None,
            },
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap();

        assert_eq!(output.text, "outside content\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reads_symlinked_file_outside_the_workspace() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("secret.txt");
        tokio::fs::write(&target, "secret content\n").await.unwrap();
        std::os::unix::fs::symlink(&target, root.path().join("link.txt")).unwrap();

        let output = read_file(
            &Workspace::new(root.path()).unwrap(),
            "link.txt",
            Selection::Lines {
                offset: None,
                limit: None,
            },
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap();

        assert_eq!(output.text, "secret content\n");
    }
}
