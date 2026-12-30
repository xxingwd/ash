//! Signed rolling builds shared by the CLI and the desktop window.
mod replace;

use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fs::File, io, sync::Arc, time::Duration};
use tempfile::TempPath;
use tokio::io::{AsyncWriteExt, BufWriter};

const RELEASE: &str = "https://api.github.com/repos/xxingwd/ash/releases/tags/main";
const DOWNLOAD: &str = "https://github.com/xxingwd/ash/releases/download/main";
const PUBLIC_KEY: &str = include_str!("../public.key");
const MAX_BINARY: u64 = 256 * 1024 * 1024;

pub enum Product {
    Cli,
    Desktop,
}

impl Product {
    fn filename(self) -> Result<&'static str> {
        match (self, std::env::consts::OS, std::env::consts::ARCH) {
            (Self::Cli, "linux", "x86_64") => Ok("ash"),
            (Self::Cli, "windows", "x86_64") => Ok("ash.exe"),
            (Self::Desktop, "windows", "x86_64") => Ok("ash-desktop.exe"),
            _ => bail!("此平台没有可用的 Ash 二进制更新"),
        }
    }
}

#[derive(Deserialize)]
struct Release {
    body: String,
}

#[derive(Deserialize)]
struct Manifest {
    commit: String,
    build: u64,
    sha256: HashMap<String, String>,
}

impl Manifest {
    fn verify(notes: &str) -> Result<Self> {
        let (json, signature) = notes
            .lines()
            .find_map(|line| line.strip_prefix("<!-- ash-update ")?.strip_suffix(" -->"))
            .and_then(|line| line.rsplit_once(' '))
            .context("发布说明缺少签名更新清单")?;
        let signature = Signature::decode(std::str::from_utf8(&STANDARD.decode(signature)?)?)?;
        PublicKey::decode(PUBLIC_KEY)?
            .verify(json.as_bytes(), &signature, false)
            .context("更新清单签名无效")?;
        let manifest: Self = serde_json::from_str(json)?;
        ensure!(
            manifest.commit.len() == 40 && manifest.commit.bytes().all(|b| b.is_ascii_hexdigit()),
            "无效的提交 SHA"
        );
        Ok(manifest)
    }

    async fn fetch(client: &reqwest::Client) -> Result<Self> {
        let mut response = client
            .get(RELEASE)
            .timeout(Duration::from_secs(15))
            .send()
            .await?
            .error_for_status()?;
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                data.len() + chunk.len() <= 1024 * 1024,
                "更新清单超过大小限制"
            );
            data.extend_from_slice(&chunk);
        }
        let release: Release = serde_json::from_slice(&data)?;
        Self::verify(&release.body)
    }

    fn digest(&self, file: &str) -> Result<&str> {
        self.sha256
            .get(file)
            .map(String::as_str)
            .context("更新清单缺少当前程序")
    }

    // The rolling download URL may now point at a more recent release.
    fn confirm_download(self, file: &str, previous: u64, digest: &str) -> Result<String> {
        ensure!(
            self.build > previous && self.digest(file)? == digest,
            "下载的程序与签名清单不符，请稍后重试"
        );
        Ok(self.commit)
    }

    fn newer_than(&self, commit: &str, build: u64) -> bool {
        self.build > build && self.commit != commit
    }
}

pub struct Updater {
    file: &'static str,
    commit: &'static str,
    build: u64,
    target: Arc<replace::Target>,
}

pub struct Update {
    client: reqwest::Client,
    file: &'static str,
    commit: String,
    build: u64,
    digest: String,
    target: Arc<replace::Target>,
}

pub struct Pending {
    target: Arc<replace::Target>,
    staged: TempPath,
    digest: String,
    commit: String,
}

impl Updater {
    pub fn new(product: Product) -> Result<Option<Self>> {
        let Some(build) = option_env!("ASH_BUILD_NUMBER") else {
            return Ok(None);
        };
        Ok(Some(Self {
            file: product.filename()?,
            commit: option_env!("ASH_BUILD_COMMIT").context("缺少构建提交")?,
            build: build.parse()?,
            target: Arc::new(replace::Target::open(std::env::current_exe()?)?),
        }))
    }

    pub async fn check(&self) -> Result<Option<Update>> {
        let client = reqwest::Client::builder()
            .https_only(true)
            .user_agent("ash-update")
            .build()?;
        let manifest = Manifest::fetch(&client).await?;
        if !manifest.newer_than(self.commit, self.build) {
            return Ok(None);
        }
        Ok(Some(Update {
            client,
            file: self.file,
            digest: manifest.digest(self.file)?.to_owned(),
            commit: manifest.commit,
            build: manifest.build,
            target: self.target.clone(),
        }))
    }
}

impl Update {
    pub fn short_commit(&self) -> &str {
        &self.commit[..8]
    }

    pub async fn download(&self, progress: impl FnMut(u64, Option<u64>)) -> Result<Pending> {
        let staged = self.target.stage()?;
        let response = self
            .client
            .get(format!("{DOWNLOAD}/{}", self.file))
            .timeout(Duration::from_secs(300))
            .send()
            .await?
            .error_for_status()?;
        let (staged, digest) = stream(response, staged, progress).await?;
        let commit = if digest == self.digest {
            self.commit.clone()
        } else {
            Manifest::fetch(&self.client)
                .await?
                .confirm_download(self.file, self.build, &digest)?
        };
        Ok(Pending {
            target: self.target.clone(),
            staged,
            digest,
            commit,
        })
    }
}

impl Pending {
    pub fn short_commit(&self) -> &str {
        &self.commit[..8]
    }

    pub fn install(self) -> Result<()> {
        // A deferred update may have spent hours on disk.
        verify_file(File::open(&self.staged)?, &self.digest)?;
        self.target.replace(self.staged)
    }
}

fn verify_file(file: File, digest: &str) -> Result<()> {
    use io::Read;
    let mut hash = Sha256::new();
    let size = io::copy(&mut file.take(MAX_BINARY + 1), &mut hash)?;
    ensure!(
        (1..=MAX_BINARY).contains(&size) && format!("{:x}", hash.finalize()) == digest,
        "待更新文件已改变"
    );
    Ok(())
}

async fn stream(
    mut response: reqwest::Response,
    staged: tempfile::NamedTempFile,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<(TempPath, String)> {
    let (file, path) = staged.into_parts();
    let mut output = BufWriter::with_capacity(256 * 1024, tokio::fs::File::from_std(file));
    let mut hash = Sha256::new();
    let total = response.content_length();
    let mut received = 0;
    while let Some(chunk) = response.chunk().await? {
        received += chunk.len() as u64;
        ensure!(received <= MAX_BINARY, "更新文件超过大小限制");
        output.write_all(&chunk).await?;
        hash.update(&chunk);
        progress(received, total);
    }
    ensure!(received > 0, "更新文件为空");
    output.flush().await?;
    output.get_ref().sync_all().await?;
    Ok((path, format!("{:x}", hash.finalize())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_offers_newer_distinct_commits() {
        let manifest = Manifest {
            commit: "a".repeat(40),
            build: 5,
            sha256: HashMap::new(),
        };
        assert!(manifest.newer_than("b", 4));
        assert!(!manifest.newer_than("b", 5));
        assert!(!manifest.newer_than("b", 6));
        assert!(!manifest.newer_than(&manifest.commit, 4));
    }

    #[test]
    fn rejects_invalid_signature() {
        assert!(Manifest::verify("<!-- ash-update {} bogus -->").is_err());
    }

    #[test]
    fn rolling_release_requires_a_newer_matching_manifest() {
        let refresh = |build| Manifest {
            commit: "b".repeat(40),
            build,
            sha256: HashMap::from([("ash.exe".into(), "next".into())]),
        };
        assert_eq!(
            refresh(6).confirm_download("ash.exe", 5, "next").unwrap(),
            "b".repeat(40)
        );
        assert!(refresh(5).confirm_download("ash.exe", 5, "next").is_err());
        assert!(refresh(6).confirm_download("ash.exe", 5, "wrong").is_err());
        assert!(refresh(6)
            .confirm_download("ash-desktop.exe", 5, "next")
            .is_err());
    }

    #[tokio::test]
    async fn cancelled_download_removes_partial_file() {
        let staged = tempfile::NamedTempFile::new().unwrap();
        let path = staged.path().to_owned();
        let body = reqwest::Body::wrap_stream(futures::stream::pending::<io::Result<Vec<u8>>>());
        let mut download = Box::pin(stream(http::Response::new(body).into(), staged, |_, _| {}));
        assert!(futures::poll!(&mut download).is_pending());
        drop(download);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn refuses_modified_staged_binary_and_cleans_it_up() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("ash");
        std::fs::write(&exe, "previous").unwrap();
        let target = Arc::new(replace::Target::open(exe.clone()).unwrap());
        let response = http::Response::new("replacement").into();
        let (staged, digest) = stream(response, target.stage().unwrap(), |_, _| {})
            .await
            .unwrap();
        let path = staged.to_path_buf();
        assert_eq!(
            path.parent().unwrap().canonicalize().unwrap(),
            dir.path().canonicalize().unwrap()
        );
        verify_file(File::open(&path).unwrap(), &digest).unwrap();
        std::fs::write(&path, "modified").unwrap();
        let pending = Pending {
            target,
            staged,
            digest,
            commit: "b".repeat(40),
        };
        assert!(pending.install().is_err());
        assert_eq!(std::fs::read(exe).unwrap(), b"previous");
        assert!(!path.exists());
    }

    #[test]
    #[ignore = "requires a signed release directory"]
    fn verify_release() {
        let dir = std::path::PathBuf::from(std::env::var_os("ASH_RELEASE_DIR").unwrap());
        let notes = std::fs::read_to_string(dir.join("notes.md")).unwrap();
        let manifest = Manifest::verify(&notes).unwrap();
        assert_eq!(manifest.commit, std::env::var("GITHUB_SHA").unwrap());
        assert_eq!(
            manifest.build.to_string(),
            std::env::var("GITHUB_RUN_NUMBER").unwrap()
        );
        assert!(Manifest::verify(&notes.replace(&manifest.commit, "forged")).is_err());
        for name in ["ash", "ash.exe", "ash-desktop.exe"] {
            verify_file(File::open(dir.join(name)).unwrap(), &manifest.sha256[name]).unwrap();
        }
    }
}
