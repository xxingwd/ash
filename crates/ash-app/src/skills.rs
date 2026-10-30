use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use ash_agent::Skill;
use serde::Serialize;
use tokio::process::Command;

use crate::App;

#[derive(Serialize)]
pub struct SkillInstallation {
    pub directory: PathBuf,
    pub names: Vec<String>,
}

impl App {
    /// Install a Git repository's skills without replacing existing directories.
    pub async fn install_skills(
        &self,
        url: &str,
        project: Option<PathBuf>,
    ) -> Result<SkillInstallation> {
        let url = url.trim();
        anyhow::ensure!(!url.is_empty(), "请填写 Git 仓库地址");
        let (directory, staging) = tokio::task::spawn_blocking(move || -> Result<_> {
            let target = match project {
                Some(project) => {
                    crate::project::canonical_working_dir(project)?.join(".agents/skills")
                }
                None => ash_core::user_agents_dir()
                    .context("无法确定用户目录")?
                    .join("skills"),
            };
            std::fs::create_dir_all(&target)?;
            let staging = tempfile::Builder::new()
                .prefix(".ash-install-")
                .tempdir_in(&target)?;
            Ok((target, staging))
        })
        .await??;
        let repository = staging.path().join("repository");
        let mut command = Command::new("git");
        command
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "clone",
                "--depth",
                "1",
                "--",
            ])
            .arg(url)
            .arg(&repository)
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let status = tokio::time::timeout(Duration::from_secs(90), command.status())
            .await
            .context("拉取技能超时，请检查仓库地址和网络")?
            .context("无法运行 git，请确认服务器已安装 Git")?;
        anyhow::ensure!(status.success(), "拉取失败，请检查 Git 地址和访问权限");
        let result = tokio::task::spawn_blocking(move || {
            let result = install_repository(&repository, &directory);
            drop(staging);
            result
        })
        .await??;
        self.reload_skills().await?;
        Ok(result)
    }
}

fn find_skills(
    directory: &Path,
    depth: usize,
    skills: &mut BTreeMap<String, PathBuf>,
) -> Result<()> {
    let manifest = directory.join("SKILL.md");
    if manifest.is_file() {
        let skill = Skill::from_markdown(&manifest, &std::fs::read_to_string(&manifest)?)?;
        anyhow::ensure!(
            !skills.contains_key(&skill.name),
            "仓库内技能名称重复：{}",
            skill.name
        );
        skills.insert(skill.name, directory.into());
    } else if depth < 6 {
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && !matches!(
                    entry.file_name().to_str(),
                    Some(".git" | "node_modules" | "target")
                )
            {
                find_skills(&entry.path(), depth + 1, skills)?;
            }
        }
    }
    Ok(())
}

fn copy_contents(source: &Path, destination: &Path) -> Result<()> {
    let mut entries = std::fs::read_dir(source)?.collect::<std::io::Result<Vec<_>>>()?;
    // Publish the manifest last so discovery never sees an incomplete skill.
    entries.sort_by_key(|entry| entry.file_name() == "SKILL.md");
    for entry in entries {
        if entry.file_name() == ".git" {
            continue;
        }
        let kind = entry.file_type()?;
        let target = destination.join(entry.file_name());
        if kind.is_dir() {
            std::fs::create_dir(&target)?;
            copy_contents(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target)?;
        } else {
            anyhow::bail!("技能目录包含不支持的文件：{}", entry.path().display());
        }
    }
    Ok(())
}

fn install_repository(repository: &Path, directory: &Path) -> Result<SkillInstallation> {
    let mut skills = BTreeMap::new();
    find_skills(repository, 0, &mut skills)?;
    anyhow::ensure!(!skills.is_empty(), "仓库中没有找到有效的 SKILL.md");
    for name in skills.keys() {
        anyhow::ensure!(!directory.join(name).exists(), "技能目录已存在：{name}");
    }
    let mut created = Vec::new();
    let result = (|| {
        for (name, source) in &skills {
            let destination = directory.join(name);
            std::fs::create_dir(&destination)?;
            created.push(destination.clone());
            copy_contents(source, &destination)?;
        }
        Ok(SkillInstallation {
            directory: directory.into(),
            names: skills.into_keys().collect(),
        })
    })();
    if result.is_err() {
        for path in created {
            let _ = std::fs::remove_dir_all(path);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(path: &Path, name: &str) {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(
            path.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: installed fixture\n---\nInstructions\n"),
        )
        .unwrap();
    }

    #[test]
    fn installs_a_repository_root_skill_under_its_manifest_name() {
        let root = tempfile::tempdir().unwrap();
        let repository = root.path().join("repository");
        let target = root.path().join(".agents/skills");
        std::fs::create_dir_all(&target).unwrap();
        skill(&repository, "review");
        std::fs::write(repository.join("reference.md"), "reference").unwrap();
        let installed = install_repository(&repository, &target).unwrap();
        assert_eq!(installed.names, ["review"]);
        assert!(Skill::discover(root.path())
            .unwrap()
            .iter()
            .any(|skill| skill.name == "review"));
        assert_eq!(
            std::fs::read_to_string(target.join("review/reference.md")).unwrap(),
            "reference"
        );
    }

    #[test]
    fn installs_collections_with_their_references_and_scripts() {
        let root = tempfile::tempdir().unwrap();
        let repository = root.path().join("repository");
        let target = root.path().join("installed");
        std::fs::create_dir(&target).unwrap();
        skill(&repository.join("skills/review"), "review");
        skill(&repository.join("skills/build"), "build");
        std::fs::write(repository.join("skills/review/reference.md"), "reference").unwrap();
        let installed = install_repository(&repository, &target).unwrap();
        assert_eq!(installed.names, ["build", "review"]);
        assert_eq!(
            std::fs::read_to_string(target.join("review/reference.md")).unwrap(),
            "reference"
        );
        assert!(install_repository(&repository, &target).is_err());
        assert_eq!(
            std::fs::read_to_string(target.join("review/reference.md")).unwrap(),
            "reference"
        );
    }

    #[test]
    fn validates_the_whole_collection_before_installing_any_skill() {
        let root = tempfile::tempdir().unwrap();
        let repository = root.path().join("repository");
        let target = root.path().join("installed");
        std::fs::create_dir(&target).unwrap();
        skill(&repository.join("valid"), "valid");
        skill(&repository.join("second"), "../invalid");
        assert!(install_repository(&repository, &target).is_err());
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn rolls_back_installation_when_a_repository_contains_unsupported_files() {
        let root = tempfile::tempdir().unwrap();
        let repository = root.path().join("fixture");
        let target = root.path().join("installed");
        std::fs::create_dir(&target).unwrap();
        skill(&repository, "fixture");
        std::os::unix::fs::symlink("/missing", repository.join("link")).unwrap();
        assert!(install_repository(&repository, &target).is_err());
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    }
}
