use super::{Output, STREAM_LIMIT};
use serde::Serialize;
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize)]
pub(super) struct LogPaths {
    stdout_path: PathBuf,
    stderr_path: PathBuf,
}

impl LogPaths {
    pub(super) fn new(directory: &Path) -> Self {
        Self {
            stdout_path: directory.join("stdout.log"),
            stderr_path: directory.join("stderr.log"),
        }
    }

    pub(super) fn create(&self) -> io::Result<(File, File)> {
        let directory = self
            .stdout_path
            .parent()
            .ok_or(io::ErrorKind::InvalidInput)?;
        let root = directory.parent().ok_or(io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(root)?;
        DirBuilder::new().mode(0o700).create(directory)?;
        Ok((
            new_stream(&self.stdout_path)?,
            new_stream(&self.stderr_path)?,
        ))
    }

    pub(super) fn preview(&self, offsets: &mut [u64; 2]) -> io::Result<Output> {
        let (stdout, stdout_end, stdout_truncated) = preview_stream(&self.stdout_path, offsets[0])?;
        let (stderr, stderr_end, stderr_truncated) = preview_stream(&self.stderr_path, offsets[1])?;
        *offsets = [stdout_end, stderr_end];
        Ok(Output {
            stdout,
            stderr,
            truncated: stdout_truncated || stderr_truncated,
        })
    }
}

fn new_stream(path: &Path) -> io::Result<File> {
    OpenOptions::new().append(true).create_new(true).open(path)
}

fn preview_stream(path: &Path, offset: u64) -> io::Result<(String, u64, bool)> {
    let mut file = File::open(path)?;
    let end = file.metadata()?.len();
    let offset = if offset > end { 0 } else { offset };
    let start = offset.max(end.saturating_sub(STREAM_LIMIT as u64));
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity((end - start) as usize);
    file.take(end - start).read_to_end(&mut bytes)?;
    let next = start + bytes.len() as u64;
    Ok((
        String::from_utf8_lossy(&bytes).into_owned(),
        next,
        start > offset,
    ))
}
