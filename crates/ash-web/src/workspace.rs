//! Read-only project resources. Paths retain the same semantics as Ash file tools.
use super::{registered_project, ApiError, WebState};
use axum::{
    body::{Body, Bytes},
    extract::{Query, State},
    http::{header, HeaderValue},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};
use tokio_util::sync::CancellationToken;

pub(super) fn routes(router: Router<WebState>) -> Router<WebState> {
    router
        .route("/api/workspace/tree", get(tree))
        .route("/api/workspace/path", get(path_info))
        .route("/api/workspace/file", get(file))
        .route("/api/workspace/git", get(git_status))
        .route("/api/workspace/git/branches", get(git_branches))
        .route("/api/workspace/git/log", get(git_log))
        .route("/api/workspace/git/commit", get(git_commit))
        .route("/api/workspace/git/diff", get(git_diff))
        .route("/api/workspace/edit-diff", post(edit_diff))
}

const MAX_BYTES: usize = 2 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ResourceRequest {
    pub directory: PathBuf,
    #[serde(default)]
    pub path: PathBuf,
}
impl ResourceRequest {
    pub async fn resolve(self, state: &WebState) -> Result<(PathBuf, PathBuf), ApiError> {
        let project = registered_project(&state.app, self.directory).await?;
        let path = project.directory.join(self.path);
        Ok((project.directory, path))
    }
}
#[derive(Serialize)]
pub(super) struct Entry {
    name: String,
    path: PathBuf,
    directory: bool,
    symlink: bool,
}
#[derive(Serialize)]
pub(super) struct Tree {
    path: PathBuf,
    entries: Vec<Entry>,
    truncated: bool,
}
#[derive(Serialize)]
pub(super) struct PathInfo {
    path: PathBuf,
    directory: bool,
}
pub(super) async fn path_info(
    State(state): State<WebState>,
    Query(query): Query<ResourceRequest>,
) -> Result<Json<PathInfo>, ApiError> {
    let (_, path) = query.resolve(&state).await?;
    tokio::select! {
        result = tokio::fs::metadata(&path) => {
            let metadata = result.map_err(read_error)?;
            Ok(Json(PathInfo { path, directory: metadata.is_dir() }))
        },
        _ = state.shutdown.cancelled() => Err(read_error("服务正在关闭")),
        _ = tokio::time::sleep(DEADLINE) => Err(read_error("路径读取超时")),
    }
}
pub(super) async fn tree(
    State(state): State<WebState>,
    Query(query): Query<ResourceRequest>,
) -> Result<Json<Tree>, ApiError> {
    let (_, path) = query.resolve(&state).await?;
    tokio::select! {
        result = read_tree(path) => result.map(Json),
        _ = state.shutdown.cancelled() => Err(read_error("服务正在关闭")),
        _ = tokio::time::sleep(DEADLINE) => Err(read_error("目录读取超时")),
    }
}
async fn read_tree(path: PathBuf) -> Result<Tree, ApiError> {
    let mut reader = tokio::fs::read_dir(&path).await.map_err(read_error)?;
    let mut entries = Vec::new();
    let mut truncated = false;
    while let Some(entry) = reader.next_entry().await.map_err(read_error)? {
        if entries.len() == 1000 {
            truncated = true;
            break;
        }
        let kind = entry.file_type().await.map_err(read_error)?;
        let directory = if kind.is_symlink() {
            tokio::fs::metadata(entry.path())
                .await
                .is_ok_and(|m| m.is_dir())
        } else {
            kind.is_dir()
        };
        entries.push(Entry {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: entry.path(),
            directory,
            symlink: kind.is_symlink(),
        });
    }
    entries.sort_by(|a, b| {
        b.directory
            .cmp(&a.directory)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(Tree {
        path,
        entries,
        truncated,
    })
}
fn read_error(error: impl std::fmt::Display) -> ApiError {
    ApiError::BadRequest(format!("无法预览：{error}"))
}

async fn read_bytes(state: &WebState, path: PathBuf) -> Result<Vec<u8>, ApiError> {
    let cancellation = state.shutdown.child_token();
    let _guard = cancellation.clone().drop_guard();
    let worker = cancellation.clone();
    let task = tokio::task::spawn_blocking(move || {
        let deadline = Instant::now() + DEADLINE;
        let mut file =
            ash_tools::open_regular(&path, "preview", &worker, deadline).map_err(read_error)?;
        ash_tools::read_limited(&mut file, MAX_BYTES, &worker, deadline).map_err(read_error)
    });
    tokio::select! {
        value = task => value.map_err(ApiError::internal)?,
        _ = state.shutdown.cancelled() => Err(read_error("服务正在关闭")),
        _ = tokio::time::sleep(DEADLINE) => Err(read_error("读取超时")),
    }
}
/// Only the file endpoint accepts a download flag; tree/Git queries remain strict.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileRequest {
    directory: PathBuf,
    #[serde(default)]
    path: PathBuf,
    download: Option<u8>,
}

pub(super) async fn file(
    State(state): State<WebState>,
    Query(query): Query<FileRequest>,
) -> Result<Response, ApiError> {
    if query.download.is_some_and(|value| value != 1) {
        return Err(ApiError::BadRequest(
            "download must be 1 when specified".into(),
        ));
    }
    let cancellation = state.shutdown.child_token();
    // Dropping the request (including a disconnected client) cancels a pending open.
    let _guard = cancellation.clone().drop_guard();
    let operation = async {
        let (_, path) = ResourceRequest {
            directory: query.directory,
            path: query.path,
        }
        .resolve(&state)
        .await?;
        let worker = cancellation.clone();
        let target = path.clone();
        let (opened, length) = tokio::task::spawn_blocking(move || {
            let opened =
                ash_tools::open_regular(&target, "read", &worker, Instant::now() + DEADLINE)
                    .map_err(read_error)?;
            let length = opened.metadata().map_err(read_error)?.len();
            Ok::<_, ApiError>((opened, length))
        })
        .await
        .map_err(ApiError::internal)??;
        let mut reader = tokio::fs::File::from_std(opened);
        let download = query.download == Some(1);
        let (body, mime) = if download {
            // Sniff a bounded prefix before headers, keeping the same opened file.
            let mut prefix = vec![0; length.min(512) as usize];
            reader.read_exact(&mut prefix).await.map_err(read_error)?;
            let mime = content_type(&path, &prefix);
            let body = Body::from_stream(file_stream(
                reader,
                Bytes::from(prefix),
                length,
                state.shutdown.clone(),
            ));
            (body, mime)
        } else {
            let bytes = preview_bytes(reader, length).await?;
            let mime = content_type(&path, &bytes);
            (Body::from(bytes), mime)
        };
        let mut response = body.into_response();
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            mime.parse().map_err(ApiError::internal)?,
        );
        headers.insert(header::CONTENT_LENGTH, length.into());
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        // A navigated HTML/SVG resource gets an opaque origin, just like the
        // preview iframe. Scripts may run but never with the application's origin.
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox allow-scripts; frame-ancestors 'self'; base-uri 'none'; form-action 'none'"),
        );
        headers.insert(
            header::CONTENT_DISPOSITION,
            disposition(&path, download)
                .parse()
                .map_err(ApiError::internal)?,
        );
        Ok(response)
    };
    tokio::select! {
        biased;
        () = state.shutdown.cancelled() => Err(ApiError::Unavailable("服务正在关闭".into())),
        result = tokio::time::timeout(DEADLINE, operation) => {
            result.map_err(|_| read_error("打开或预览读取超时"))?
        }
    }
}

async fn preview_bytes(reader: impl AsyncRead + Unpin, length: u64) -> Result<Vec<u8>, ApiError> {
    if length > MAX_BYTES as u64 {
        return Err(ApiError::PayloadTooLarge(
            "文件预览超过 2 MiB，请下载文件".into(),
        ));
    }
    // Read one byte beyond the cap to detect growth, without unbounded allocation.
    let mut bytes = Vec::new();
    reader
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(read_error)?;
    if bytes.len() > MAX_BYTES {
        return Err(ApiError::PayloadTooLarge(
            "文件预览超过 2 MiB，请下载文件".into(),
        ));
    }
    if bytes.len() as u64 != length {
        return Err(ApiError::Conflict(
            "文件在读取期间变化，请刷新后重试".into(),
        ));
    }
    Ok(bytes)
}

/// Each poll reads at most one chunk. Dropping the body drops the reader; no
/// download task or whole-file buffer survives a disconnected client.
fn file_stream(
    reader: impl AsyncRead + Unpin + Send + 'static,
    prefix: Bytes,
    length: u64,
    shutdown: CancellationToken,
) -> impl futures::Stream<Item = Result<Bytes, std::io::Error>> + Send {
    futures::stream::try_unfold(
        (reader, Some(prefix), length, shutdown),
        |(mut reader, mut prefix, remaining, shutdown)| async move {
            if remaining == 0 {
                return Ok(None);
            }
            let bytes = if let Some(prefix) = prefix.take().filter(|bytes| !bytes.is_empty()) {
                if shutdown.is_cancelled() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "服务正在关闭",
                    ));
                }
                prefix
            } else {
                let mut bytes = vec![0; remaining.min(64 * 1024) as usize];
                let count = tokio::select! {
                    biased;
                    () = shutdown.cancelled() => return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted, "服务正在关闭",
                    )),
                    count = reader.read(&mut bytes) => count?,
                };
                if count == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "file shortened during download",
                    ));
                }
                bytes.truncate(count);
                Bytes::from(bytes)
            };
            let remaining = remaining - bytes.len() as u64;
            Ok(Some((bytes, (reader, prefix, remaining, shutdown))))
        },
    )
}

fn content_type(path: &Path, bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        match path
            .extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("html" | "htm") => "text/html; charset=utf-8",
            Some("svg") => "image/svg+xml",
            Some("xhtml") => "application/xhtml+xml",
            Some("js" | "mjs" | "cjs") => "text/javascript; charset=utf-8",
            Some("css") => "text/css; charset=utf-8",
            Some("json" | "map") => "application/json",
            _ if !bytes.contains(&0)
                && std::str::from_utf8(bytes)
                    .map_or_else(|error| error.error_len().is_none(), |_| true) =>
            {
                "text/plain; charset=utf-8"
            }
            _ => "application/octet-stream",
        }
    }
}

fn disposition(path: &Path, download: bool) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let name: String = name
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '"' | '\\' | '/') {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let fallback: String = name
        .chars()
        .map(|ch| if ch.is_ascii() { ch } else { '_' })
        .collect();
    let mut encoded = String::new();
    for byte in name.bytes() {
        // RFC 8187 attr-char; encode %, apostrophes, spaces and UTF-8 bytes.
        if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    let kind = if download { "attachment" } else { "inline" };
    format!("{kind}; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

struct GitOutput {
    success: bool,
    bytes: Vec<u8>,
}

async fn git_run(
    state: &WebState,
    directory: &Path,
    args: &[&str],
    path: Option<&Path>,
) -> Result<GitOutput, ApiError> {
    let mut command = Command::new("git");
    command
        .current_dir(directory)
        .args(["--no-pager", "-c", "color.ui=false"])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(path) = path {
        command.arg("--").arg(path);
    }
    let mut child = command.spawn().map_err(read_error)?;
    let mut output = child
        .stdout
        .take()
        .ok_or_else(|| read_error("Git 没有输出管道"))?
        .take((MAX_BYTES + 1) as u64);
    let mut bytes = Vec::new();
    let operation = async {
        output.read_to_end(&mut bytes).await.map_err(read_error)?;
        if bytes.len() > MAX_BYTES {
            return Err(read_error("Git 输出超过 2 MiB"));
        }
        let status = child.wait().await.map_err(read_error)?;
        Ok(GitOutput {
            success: status.success(),
            bytes,
        })
    };
    tokio::select! {
        result = operation => result,
        _ = state.shutdown.cancelled() => Err(read_error("服务正在关闭")),
        _ = tokio::time::sleep(DEADLINE) => Err(read_error("Git 查询超时")),
    }
}

async fn git(
    state: &WebState,
    directory: &Path,
    args: &[&str],
    path: Option<&Path>,
) -> Result<Vec<u8>, ApiError> {
    let output = git_run(state, directory, args, path).await?;
    if !output.success {
        return Err(read_error("当前目录不是 Git 仓库，或 Git 查询失败"));
    }
    Ok(output.bytes)
}
#[derive(Serialize)]
pub(super) struct GitFile {
    path: String,
    previous: Option<String>,
    index: String,
    worktree: String,
}
#[derive(Serialize)]
pub(super) struct GitStatus {
    root: PathBuf,
    files: Vec<GitFile>,
}
async fn git_root(state: &WebState, directory: &Path) -> Result<PathBuf, ApiError> {
    let output = git(state, directory, &["rev-parse", "--show-toplevel"], None).await?;
    Ok(PathBuf::from(
        String::from_utf8_lossy(&output).trim_end_matches('\n'),
    ))
}
// Deleted directories still have a diff; start Git in their nearest existing ancestor.
async fn existing_directory(state: &WebState, path: &Path) -> Result<PathBuf, ApiError> {
    let operation = async {
        let mut current = path;
        loop {
            match tokio::fs::metadata(current).await {
                Ok(metadata) if metadata.is_dir() => return Ok(current.to_path_buf()),
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(read_error(error)),
            }
            current = current
                .parent()
                .ok_or_else(|| read_error("找不到 Git 差异所在目录"))?;
        }
    };
    tokio::select! {
        result = operation => result,
        _ = state.shutdown.cancelled() => Err(read_error("服务正在关闭")),
        _ = tokio::time::sleep(DEADLINE) => Err(read_error("Git 目录读取超时")),
    }
}
fn parse_status(bytes: &[u8]) -> Vec<GitFile> {
    let mut records = bytes
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty());
    let mut files = Vec::new();
    while let Some(record) = records.next() {
        if record.len() < 4 {
            continue;
        }
        let renamed = record[..2].iter().any(|byte| matches!(byte, b'R' | b'C'));
        files.push(GitFile {
            path: String::from_utf8_lossy(&record[3..]).into_owned(),
            previous: if renamed {
                records
                    .next()
                    .map(|record| String::from_utf8_lossy(record).into_owned())
            } else {
                None
            },
            index: (record[0] as char).to_string(),
            worktree: (record[1] as char).to_string(),
        });
    }
    files
}
pub(super) async fn git_status(
    State(state): State<WebState>,
    Query(query): Query<ResourceRequest>,
) -> Result<Json<GitStatus>, ApiError> {
    let (_, directory) = query.resolve(&state).await?;
    let root = git_root(&state, &directory).await?;
    let output = git(
        &state,
        &directory,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
        None,
    )
    .await?;
    Ok(Json(GitStatus {
        root,
        files: parse_status(&output),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BranchRequest {
    directory: PathBuf,
}

#[derive(Serialize)]
struct GitBranches {
    current: Option<String>,
    branches: Vec<String>,
    dirty: bool,
}

async fn git_branches(
    State(state): State<WebState>,
    Query(query): Query<BranchRequest>,
) -> Result<Json<GitBranches>, ApiError> {
    let directory = registered_project(&state.app, query.directory)
        .await?
        .directory;
    if git_root(&state, &directory).await? != directory {
        return Err(read_error("请从 Git 仓库根目录新建分支"));
    }
    let (output, status) = tokio::try_join!(
        git(
            &state,
            &directory,
            &[
                "for-each-ref",
                "--format=%(HEAD)%(refname)%00%(symref)",
                "refs/heads",
                "refs/remotes",
            ],
            None,
        ),
        git(
            &state,
            &directory,
            &["status", "--porcelain=v1", "-z", "--untracked-files=normal"],
            None
        )
    )?;
    let mut current = None;
    let mut branches = Vec::new();
    for line in std::str::from_utf8(&output).map_err(read_error)?.lines() {
        // Skip symbolic aliases such as origin/HEAD.
        let Some(line) = line.strip_suffix('\0') else {
            continue;
        };
        let (marker, reference) = line.split_at(1);
        if marker == "*" {
            current = Some(reference.to_owned());
        }
        branches.push(reference.to_owned());
    }
    if current.is_none()
        && !git_run(
            &state,
            &directory,
            &["rev-parse", "--verify", "--quiet", "HEAD"],
            None,
        )
        .await?
        .success
    {
        return Err(read_error("当前仓库还没有可用的 HEAD 提交"));
    }
    Ok(Json(GitBranches {
        current,
        branches,
        dirty: !status.is_empty(),
    }))
}

const LOG_FORMAT: &str = "--format=%H%x00%P%x00%an%x00%ct%x00%D%x00%s";
// Bound each response, independently of how far back in history it starts.
const MAX_LOG_PAGE_SIZE: usize = 1000;
#[derive(Serialize)]
pub(super) struct GitCommit {
    hash: String,
    parents: Vec<String>,
    author: String,
    committed_at: i64,
    subject: String,
    refs: Vec<String>,
}
#[derive(Serialize)]
pub(super) struct GitLog {
    root: PathBuf,
    commits: Vec<GitCommit>,
    next_cursor: Option<String>,
}
#[derive(Serialize)]
pub(super) struct GitCommitDetail {
    commit: GitCommit,
    diff: String,
}
fn parse_log(bytes: &[u8]) -> Vec<GitCommit> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(parse_commit)
        .collect()
}
fn parse_commit(line: &str) -> Option<GitCommit> {
    let mut fields = line.split('\0');
    let hash = fields.next()?.to_owned();
    let parents = fields
        .next()?
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let author = fields.next()?.to_owned();
    let committed_at = fields.next()?.parse().ok()?;
    let refs = fields
        .next()?
        .split(", ")
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    Some(GitCommit {
        hash,
        parents,
        author,
        committed_at,
        subject: fields.next().unwrap_or_default().to_owned(),
        refs,
    })
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GitLogRequest {
    directory: PathBuf,
    #[serde(default)]
    limit: Option<usize>,
    cursor: Option<String>,
}

fn parse_log_cursor(cursor: &str) -> Option<(&str, i32)> {
    let (revision, offset) = cursor.split_once(':')?;
    if !matches!(revision.len(), 40 | 64)
        || !revision.bytes().all(|byte| byte.is_ascii_hexdigit())
        || !offset.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    // Git accepts a signed 32-bit integer for --skip.
    Some((revision, offset.parse().ok()?))
}

pub(super) async fn git_log(
    State(state): State<WebState>,
    Query(query): Query<GitLogRequest>,
) -> Result<Json<GitLog>, ApiError> {
    let cursor = query
        .cursor
        .as_deref()
        .map(|cursor| parse_log_cursor(cursor).ok_or_else(|| read_error("无效的历史游标")))
        .transpose()?;
    let (_, directory) = ResourceRequest {
        directory: query.directory,
        path: PathBuf::new(),
    }
    .resolve(&state)
    .await?;
    let root = git_root(&state, &directory).await?;
    let limit = query.limit.unwrap_or(50).clamp(1, MAX_LOG_PAGE_SIZE);
    let head;
    let (revision, offset) = match cursor {
        Some(cursor) => cursor,
        None => {
            // Resolve HEAD once so every page walks the same history, even if HEAD moves.
            head = git_run(
                &state,
                &root,
                &["rev-parse", "--verify", "--quiet", "HEAD"],
                None,
            )
            .await?;
            if !head.success {
                return Ok(Json(GitLog {
                    root,
                    commits: Vec::new(),
                    next_cursor: None,
                }));
            }
            (
                std::str::from_utf8(&head.bytes).map_err(read_error)?.trim(),
                0,
            )
        }
    };
    let skip = format!("--skip={offset}");
    let count = format!("--max-count={}", limit + 1);
    let output = git(
        &state,
        &root,
        &[
            "log",
            "--topo-order",
            "--no-show-signature",
            "--decorate=short",
            LOG_FORMAT,
            &skip,
            &count,
            revision,
            "--",
        ],
        None,
    )
    .await?;
    let mut commits = parse_log(&output);
    let next_cursor = if commits.len() > limit {
        commits.truncate(limit);
        let next_offset = offset
            .checked_add(limit as i32)
            .ok_or_else(|| read_error("Git 历史偏移超出范围"))?;
        Some(format!("{revision}:{next_offset}"))
    } else {
        None
    };
    Ok(Json(GitLog {
        root,
        commits,
        next_cursor,
    }))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GitCommitRequest {
    directory: PathBuf,
    hash: String,
}
pub(super) async fn git_commit(
    State(state): State<WebState>,
    Query(query): Query<GitCommitRequest>,
) -> Result<Json<GitCommitDetail>, ApiError> {
    if !(4..=64).contains(&query.hash.len())
        || !query.hash.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(read_error("无效的提交标识"));
    }
    let (_, directory) = ResourceRequest {
        directory: query.directory,
        path: PathBuf::new(),
    }
    .resolve(&state)
    .await?;
    let root = git_root(&state, &directory).await?;
    let revision = format!("{}^{{commit}}", query.hash);
    let resolved = git_run(
        &state,
        &root,
        &["rev-parse", "--verify", "--quiet", &revision],
        None,
    )
    .await?;
    if !resolved.success {
        return Err(read_error("找不到提交"));
    }
    let hash = String::from_utf8_lossy(&resolved.bytes).trim().to_owned();
    let meta = git(
        &state,
        &root,
        &[
            "log",
            "-1",
            "--no-show-signature",
            "--decorate=short",
            LOG_FORMAT,
            &hash,
        ],
        None,
    )
    .await?;
    let commit = parse_log(&meta)
        .into_iter()
        .next()
        .ok_or_else(|| read_error("找不到提交"))?;
    // A merge shows its change relative to the first parent instead of a combined diff.
    let diff = git(
        &state,
        &root,
        &[
            "show",
            "--no-show-signature",
            "--first-parent",
            "--format=",
            "--no-ext-diff",
            "--no-textconv",
            "--unified=3",
            "--find-renames",
            &hash,
        ],
        None,
    )
    .await?;
    Ok(Json(GitCommitDetail {
        commit,
        diff: String::from_utf8_lossy(&diff).into_owned(),
    }))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GitDiffRequest {
    directory: PathBuf,
    path: PathBuf,
    #[serde(default)]
    staged: bool,
}
#[derive(Serialize)]
pub(super) struct DiffPreview {
    pub path: PathBuf,
    pub diff: String,
}
pub(super) async fn git_diff(
    State(state): State<WebState>,
    Query(query): Query<GitDiffRequest>,
) -> Result<Json<DiffPreview>, ApiError> {
    let (_, path) = ResourceRequest {
        directory: query.directory,
        path: query.path,
    }
    .resolve(&state)
    .await?;
    let parent = path
        .parent()
        .ok_or_else(|| read_error("无效的 Git 差异路径"))?;
    let parent = existing_directory(&state, parent).await?;
    let root = git_root(&state, &parent).await?;
    let relative = path
        .strip_prefix(&root)
        .map_err(|_| read_error("Git 差异路径需位于当前仓库中"))?;
    let mut args = vec!["diff", "--no-ext-diff", "--no-textconv", "--unified=3"];
    if query.staged {
        args.push("--cached");
    }
    let output = git(&state, &root, &args, Some(relative)).await?;
    let mut diff = String::from_utf8_lossy(&output).into_owned();
    if diff.is_empty() && !query.staged {
        let status = git(
            &state,
            &root,
            &["status", "--porcelain=v1", "-z"],
            Some(relative),
        )
        .await?;
        if status.starts_with(b"?? ") {
            let bytes = read_bytes(&state, path.clone()).await?;
            if let Ok(text) = String::from_utf8(bytes) {
                diff = make_diff(
                    &state,
                    vec![Edit {
                        old_text: String::new(),
                        new_text: text,
                    }],
                    relative.to_string_lossy().into_owned(),
                )
                .await?;
            } else {
                diff = "Binary file added".into();
            }
        }
    }
    Ok(Json(DiffPreview { path, diff }))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edit {
    #[serde(rename = "oldText")]
    old_text: String,
    #[serde(rename = "newText")]
    new_text: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EditRequest {
    directory: PathBuf,
    path: PathBuf,
    edits: Vec<Edit>,
}
fn patch(before: &str, after: &str, path: &str, deadline: Instant) -> String {
    similar::TextDiff::configure()
        .deadline(deadline)
        .diff_lines(before, after)
        .unified_diff()
        .header(&format!("a/{path}"), &format!("b/{path}"))
        .to_string()
}
async fn make_diff(state: &WebState, edits: Vec<Edit>, name: String) -> Result<String, ApiError> {
    let cancellation = state.shutdown.child_token();
    let _guard = cancellation.clone().drop_guard();
    let worker = cancellation.clone();
    let task = tokio::task::spawn_blocking(move || {
        let deadline = Instant::now() + DEADLINE;
        edits
            .iter()
            .map(|edit| {
                if worker.is_cancelled() || Instant::now() >= deadline {
                    return Err(read_error("差异计算已取消或超时"));
                }
                Ok(patch(&edit.old_text, &edit.new_text, &name, deadline))
            })
            .collect::<Result<Vec<_>, ApiError>>()
            .map(|parts| parts.join("\n"))
    });
    tokio::select! {
        value = task => value.map_err(ApiError::internal)?,
        _ = state.shutdown.cancelled() => Err(read_error("服务正在关闭")),
        _ = tokio::time::sleep(DEADLINE) => Err(read_error("差异计算超时")),
    }
}
pub(super) async fn edit_diff(
    State(state): State<WebState>,
    Json(query): Json<EditRequest>,
) -> Result<Json<DiffPreview>, ApiError> {
    let (directory, path) = ResourceRequest {
        directory: query.directory,
        path: query.path,
    }
    .resolve(&state)
    .await?;
    let name = path
        .strip_prefix(&directory)
        .unwrap_or(&path)
        .to_string_lossy()
        .into_owned();
    let diff = make_diff(&state, query.edits, name).await?;
    Ok(Json(DiffPreview { path, diff }))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_renames_and_paths_with_spaces() {
        let files = parse_status(b"R  new name\0old name\0 M next\0?? untracked\0");
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].path, "new name");
        assert_eq!(files[0].previous.as_deref(), Some("old name"));
        assert_eq!(files[1].worktree, "M");
    }
    #[test]
    fn parses_commit_rows_with_parents_and_refs() {
        let commits = parse_log(
            b"abc\x00def ghi\x00Fixture\x001700000000\x00HEAD -> main, tag: v1\x00merge\n\
              def\x00\x00Fixture\x001699999999\x00\x00root\n",
        );
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].parents, ["def", "ghi"]);
        assert_eq!(commits[0].refs, ["HEAD -> main", "tag: v1"]);
        assert_eq!(commits[0].subject, "merge");
        assert_eq!(commits[0].committed_at, 1_700_000_000);
        assert!(commits[1].parents.is_empty());
        assert!(commits[1].refs.is_empty());
        assert_eq!(commits[1].subject, "root");
    }
}

#[cfg(test)]
#[path = "workspace/file_tests.rs"]
mod file_tests;

#[cfg(test)]
#[path = "workspace/session_tests.rs"]
mod session_tests;
