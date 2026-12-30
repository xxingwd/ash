use anyhow::{Context, Result};
use semver::Version;
use std::{fs, os::windows::fs::MetadataExt, path::Path, time::Duration};
use tauri::{
    menu::{Menu, MenuItem},
    utils::{config::BundleType, platform::bundle_type},
    Manager, WebviewWindow, Wry,
};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_updater::{Update, Updater, UpdaterExt};
use tokio::sync::{mpsc, oneshot};

const FIRST_CHECK: Duration = Duration::from_secs(15);
const CHECK_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);
const RESTART_FOR_UPDATE: i32 = 42;

pub struct Pending {
    update: Update,
    bytes: Vec<u8>,
}

impl Pending {
    pub fn install(self) -> Result<()> {
        self.update
            .install(self.bytes)
            .context("启动更新安装程序失败")
    }
}

pub fn run(desktop: tauri::App, window: WebviewWindow) -> Result<Option<Pending>> {
    if option_env!("ASH_BUILD_COMMIT").is_none() || !matches!(bundle_type(), Some(BundleType::Nsis))
    {
        desktop.run_return(|_, _| {});
        return Ok(None);
    }

    let item = MenuItem::new(&window, "检查更新…", true, None::<&str>)?;
    window.set_menu(Menu::with_items(&window, &[&item])?)?;
    let (manual, mut clicks) = mpsc::channel(1);
    let id = item.id().clone();
    window.on_menu_event(move |_, event| {
        if event.id() == &id {
            let _ = manual.try_send(());
        }
    });

    let (send, mut pending) = oneshot::channel();
    let worker = tauri::async_runtime::spawn(async move {
        let info = window.app_handle().package_info();
        if let Err(error) = cleanup_installers(&std::env::temp_dir(), &info.name, &info.version) {
            eprintln!("清理更新包失败: {error}");
        }
        let mut delay = FIRST_CHECK;
        loop {
            let manual = match tokio::time::timeout(delay, clicks.recv()).await {
                Ok(Some(())) => true,
                Ok(None) => return,
                Err(_) => false,
            };
            delay = CHECK_INTERVAL;
            let result = check_update(&window, &item, manual).await;
            match result {
                Ok(Some(update)) => {
                    if send.send(update).is_err() {
                        return;
                    }
                    if let Err(error) = offer_restart(&window, &item, &mut clicks).await {
                        show_error(&window, error);
                    }
                    return;
                }
                Ok(None) => {}
                Err(error) => show_error(&window, error),
            }
            if let Err(error) = item
                .set_text("检查更新…")
                .and_then(|_| item.set_enabled(true))
            {
                eprintln!("恢复更新菜单失败: {error}");
                return;
            }
        }
    });

    let exit = desktop.run_return(|_, _| {});
    worker.abort();
    if exit != 0 && exit != RESTART_FOR_UPDATE {
        anyhow::bail!("桌面窗口异常退出，退出码 {exit}");
    }
    // A normal close installs a staged update without reopening the window.
    Ok(pending.try_recv().ok().map(|mut pending| {
        pending.update = pending
            .update
            .restart_after_install(exit == RESTART_FOR_UPDATE);
        pending
    }))
}

fn show_error(window: &WebviewWindow, error: anyhow::Error) {
    window
        .dialog()
        .message(format!("{error:#}"))
        .parent(window)
        .title("Ash 更新失败")
        .kind(MessageDialogKind::Error)
        .show(|_| {});
}

async fn confirm(window: &WebviewWindow, message: &str, yes: &str, later: &str) -> Result<bool> {
    let (send, answer) = oneshot::channel();
    window
        .dialog()
        .message(message)
        .title("Ash Desktop 更新")
        .parent(window)
        .buttons(MessageDialogButtons::OkCancelCustom(
            yes.into(),
            later.into(),
        ))
        .show(move |confirmed| {
            let _ = send.send(confirmed);
        });
    Ok(answer.await?)
}

async fn offer_restart(
    window: &WebviewWindow,
    item: &MenuItem<Wry>,
    clicks: &mut mpsc::Receiver<()>,
) -> Result<()> {
    item.set_text("更新已就绪")?;
    if !confirm(
        window,
        "更新已通过验证。重启会停止本机运行中的任务，请先保存工作。也可以在下次正常退出时安装。",
        "立即重启",
        "退出时安装",
    )
    .await?
    {
        item.set_text("重启并安装更新")?;
        item.set_enabled(true)?;
        if clicks.recv().await.is_none() {
            return Ok(());
        }
    }
    window.app_handle().exit(RESTART_FOR_UPDATE);
    Ok(())
}

fn updater<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Result<Updater> {
    Ok(app
        .updater_builder()
        .timeout(Duration::from_secs(15))
        // run_return already performs Tauri cleanup before Pending::install.
        .on_before_exit(|| {})
        .version_comparator(|current, remote| {
            remote.version.build != current.build && remote.version.cmp_precedence(&current).is_gt()
        })
        .build()?)
}

fn valid_commit(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn available_update(window: &WebviewWindow) -> Result<Option<(Update, String)>> {
    let Some(update) = updater(window.app_handle())?.check().await? else {
        return Ok(None);
    };
    anyhow::ensure!(
        update.download_url.scheme() == "https",
        "更新包必须使用 HTTPS"
    );
    let (_, sha) = update
        .version
        .split_once('+')
        .context("更新清单缺少提交 SHA")?;
    anyhow::ensure!(valid_commit(sha), "无效的更新提交 SHA");
    let short = sha[..8].to_owned();
    Ok(Some((update, short)))
}

async fn check_update(
    window: &WebviewWindow,
    item: &MenuItem<Wry>,
    manual: bool,
) -> Result<Option<Pending>> {
    item.set_enabled(false)?;
    item.set_text("正在检查更新…")?;
    let (update, sha) = match available_update(window).await {
        Ok(Some(update)) => update,
        Ok(None) => {
            if manual {
                window
                    .dialog()
                    .message("已是最新构建。")
                    .title("Ash Desktop")
                    .parent(window)
                    .show(|_| {});
            }
            return Ok(None);
        }
        Err(error) if !manual => {
            eprintln!("后台检查更新失败: {error}");
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let message = format!("发现新构建 {sha}。下载并验证后，可以选择立即重启或退出时安装。");
    if !confirm(window, &message, "下载更新", "稍后").await? {
        return Ok(None);
    }
    download(update, item).await.map(Some)
}

async fn download(mut update: Update, item: &MenuItem<Wry>) -> Result<Pending> {
    item.set_text("正在下载更新…")?;
    update.timeout = Some(Duration::from_secs(180));
    let mut received = 0u64;
    let mut last = None;
    let bytes = update
        .download(
            |len, total| {
                received += len as u64;
                let progress = download_progress(received, total);
                if last != Some(progress) {
                    let label = match progress {
                        Progress::Percent(n) => format!("正在下载更新 {n}%"),
                        Progress::Mib(n) => format!("已下载 {n} MiB"),
                    };
                    if let Err(error) = item.set_text(label) {
                        eprintln!("显示更新进度失败: {error}");
                    }
                    last = Some(progress);
                }
            },
            || {
                if let Err(error) = item.set_text("正在验证更新…") {
                    eprintln!("显示更新状态失败: {error}");
                }
            },
        )
        .await?;
    Ok(Pending { update, bytes })
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Progress {
    Percent(u64),
    Mib(u64),
}

fn download_progress(received: u64, total: Option<u64>) -> Progress {
    match total {
        Some(size) if size > 0 => Progress::Percent((received * 100 / size).min(100)),
        _ => Progress::Mib(received / (1024 * 1024)),
    }
}

// Tauri leaves the running NSIS executable in a per-update temporary directory.
// Remove only the expected file, never a directory tree or a newer installer.
fn cleanup_installers(root: &Path, name: &str, current: &Version) -> std::io::Result<()> {
    let prefix = format!("{name}-");
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let filename = entry.file_name();
        let Some((version, suffix)) = filename
            .to_str()
            .and_then(|n| n.strip_prefix(&prefix))
            .and_then(|n| n.split_once("-updater-"))
        else {
            continue;
        };
        let Ok(version) = Version::parse(version) else {
            continue;
        };
        if suffix.is_empty() || version > *current || !valid_commit(version.build.as_str()) {
            continue;
        }
        let metadata = entry.metadata()?;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            continue;
        }
        let path = entry
            .path()
            .join(format!("{prefix}{version}-installer.exe"));
        if path.is_file() {
            fs::remove_file(path)?;
            if let Err(error) = fs::remove_dir(entry.path()) {
                if error.kind() != std::io::ErrorKind::DirectoryNotEmpty {
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, path::PathBuf};

    #[test]
    fn reports_percentage_or_bytes_when_size_is_unknown() {
        assert_eq!(download_progress(120, Some(300)), Progress::Percent(40));
        assert_eq!(download_progress(101, Some(100)), Progress::Percent(100));
        assert_eq!(download_progress(2 << 20, None), Progress::Mib(2));
        assert_eq!(download_progress(1 << 20, Some(0)), Progress::Mib(1));
    }

    #[test]
    fn cleanup_removes_only_installed_updates_and_preserves_other_files() {
        let root = tempfile::tempdir().unwrap();
        let stage = |name: &str, patch: u32| {
            let id = format!("{name}-1.0.{patch}+{}", "b".repeat(40));
            let dir = root.path().join(format!("{id}-updater-abc123"));
            fs::create_dir(&dir).unwrap();
            let installer = dir.join(format!("{id}-installer.exe"));
            fs::write(&installer, b"fixture").unwrap();
            installer
        };
        let old = stage("Ash Desktop", 1);
        let installed = stage("Ash Desktop", 2);
        let future = stage("Ash Desktop", 3);
        let other = stage("Other", 1);
        let unrelated = old.with_file_name("keep.txt");
        fs::write(&unrelated, b"keep").unwrap();
        let current = format!("1.0.2+{}", "b".repeat(40)).parse().unwrap();
        cleanup_installers(root.path(), "Ash Desktop", &current).unwrap();
        assert!(!old.exists());
        assert!(!installed.parent().unwrap().exists());
        assert!(future.exists() && other.exists() && unrelated.exists());
    }

    fn test_updater() -> Updater {
        let mut context = tauri::generate_context!();
        context.package_info_mut().version = "0.1.0+aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse()
            .unwrap();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_updater::Builder::new().build())
            .build(context)
            .unwrap();
        updater(app.handle()).unwrap()
    }

    fn manifest(version: &str, signature: &str) -> serde_json::Value {
        json!({
            "version": version,
            "platforms": {"windows-x86_64": {
                "url": "https://example.org/ash-setup.exe", "signature": signature
            }}
        })
    }

    #[test]
    fn only_offers_newer_builds_of_a_different_commit() {
        let updater = test_updater();
        let offered = |version| {
            updater
                .restore_update(manifest(version, ""))
                .unwrap()
                .is_some()
        };
        assert!(!offered("0.0.9+bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"));
        assert!(!offered("0.1.0+bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"));
        assert!(!offered("0.1.1+aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
        assert!(offered("0.1.1+bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"));
    }

    #[test]
    #[ignore = "requires the signed release installer"]
    fn verifies_release_installer_and_signed_version() {
        let release = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../release");
        let mut bytes = fs::read(release.join("ash-desktop-setup.exe")).unwrap();
        let signature = fs::read_to_string(release.join("ash-desktop-setup.exe.sig")).unwrap();
        let version = std::env::var("ASH_DESKTOP_VERSION").unwrap();
        let updater = test_updater();
        let restore = |v| {
            updater
                .restore_update(manifest(v, signature.trim()))
                .unwrap()
                .unwrap()
        };
        let update = restore(&version);
        update.verify(&bytes).unwrap();
        assert!(restore("99.0.0+forged").verify(&bytes).is_err());
        bytes[0] ^= 1;
        assert!(update.verify(&bytes).is_err());
    }
}
