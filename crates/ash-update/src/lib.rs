//! Signed rolling builds shared by the CLI and the desktop window.
mod replace;

use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, time::Duration};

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

    fn newer_than(&self, commit: &str, build: u64) -> bool {
        self.build > build && self.commit != commit
    }
}

pub struct Updater {
    file: &'static str,
    client: reqwest::Client,
    commit: &'static str,
    build: u64,
    target: replace::Target,
}

pub struct Update<'a> {
    updater: &'a Updater,
    commit: String,
    digest: String,
}

pub struct Verified(Vec<u8>);

impl Updater {
    pub fn new(product: Product) -> Result<Option<Self>> {
        let Some(build) = option_env!("ASH_BUILD_NUMBER") else {
            return Ok(None);
        };
        Ok(Some(Self {
            file: product.filename()?,
            commit: option_env!("ASH_BUILD_COMMIT").context("缺少构建提交")?,
            build: build.parse()?,
            client: reqwest::Client::builder()
                .https_only(true)
                .user_agent("ash-update")
                .build()?,
            target: replace::Target::current()?,
        }))
    }

    pub async fn check(&self) -> Result<Option<Update<'_>>> {
        let response = self
            .client
            .get(RELEASE)
            .timeout(Duration::from_secs(15))
            .send()
            .await?
            .error_for_status()?;
        let release: Release =
            serde_json::from_slice(&read(response, 1024 * 1024, |_, _| {}).await?)?;
        let mut manifest = Manifest::verify(&release.body)?;
        if !manifest.newer_than(self.commit, self.build) {
            return Ok(None);
        }
        Ok(Some(Update {
            commit: manifest.commit,
            updater: self,
            digest: manifest
                .sha256
                .remove(self.file)
                .context("更新清单缺少当前程序")?,
        }))
    }

    pub fn install(self, binary: Verified) -> Result<()> {
        self.target.replace(&binary.0)
    }
}

impl Update<'_> {
    pub fn short_commit(&self) -> &str {
        &self.commit[..8]
    }

    pub async fn download(&self, progress: impl FnMut(u64, Option<u64>)) -> Result<Verified> {
        let response = self
            .updater
            .client
            .get(format!("{DOWNLOAD}/{}", self.updater.file))
            .timeout(Duration::from_secs(300))
            .send()
            .await?
            .error_for_status()?;
        let bytes = read(response, MAX_BINARY, progress).await?;
        verify(bytes, &self.digest)
    }
}

fn verify(bytes: Vec<u8>, digest: &str) -> Result<Verified> {
    ensure!(
        !bytes.is_empty() && format!("{:x}", Sha256::digest(&bytes)) == digest,
        "下载的程序与签名清单不符，请稍后重试"
    );
    Ok(Verified(bytes))
}

async fn read(
    mut response: reqwest::Response,
    limit: u64,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<Vec<u8>> {
    let total = response.content_length();
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            (data.len() + chunk.len()) as u64 <= limit,
            "更新文件超过大小限制"
        );
        data.extend_from_slice(&chunk);
        progress(data.len() as u64, total);
    }
    Ok(data)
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
    fn rejects_unsigned_or_corrupt_payloads() {
        assert!(Manifest::verify("<!-- ash-update {} bogus -->").is_err());
        let hash = format!("{:x}", Sha256::digest(b"expected"));
        assert!(verify(b"wrong".to_vec(), &hash).is_err());
        assert!(verify(b"expected".to_vec(), &hash).is_ok());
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
            verify(
                std::fs::read(dir.join(name)).unwrap(),
                &manifest.sha256[name],
            )
            .unwrap();
        }
    }
}
