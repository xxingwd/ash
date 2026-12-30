use anyhow::{Context, Result};
use std::{sync::mpsc, time::Duration};
use tauri::{
    menu::{Menu, MenuItem},
    utils::{config::BundleType, platform::bundle_type},
    Manager, WebviewWindow, Wry,
};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_updater::{Update, Updater, UpdaterExt};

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

pub fn attach(window: &WebviewWindow) -> Result<mpsc::Receiver<Pending>> {
    let (send, pending) = mpsc::channel();
    // The Tauri bundler marks the installed executable. Never turn a portable
    // copy into an installation or check for updates in development builds.
    if option_env!("ASH_BUILD_COMMIT").is_none() || !matches!(bundle_type(), Some(BundleType::Nsis))
    {
        return Ok(pending);
    }
    let item = MenuItem::new(window, "检查更新…", true, None::<&str>)?;
    window.set_menu(Menu::with_items(window, &[&item])?)?;
    let window = window.clone();
    let app = window.app_handle().clone();
    let id = item.id().clone();
    let check = move |manual| {
        if !item.is_enabled()? {
            return Ok(());
        }
        item.set_enabled(false)?;
        let (window, item, send) = (window.clone(), item.clone(), send.clone());
        tauri::async_runtime::spawn(async move {
            let result = check_update(&window, &item, manual).await;
            match result {
                Ok(Some(update)) => {
                    if send.send(update).is_ok() {
                        window.app_handle().exit(0);
                    }
                    return;
                }
                Ok(None) => {}
                Err(error) => {
                    window
                        .dialog()
                        .message(format!("{error:#}"))
                        .parent(&window)
                        .title("Ash 更新失败")
                        .kind(MessageDialogKind::Error)
                        .show(|_| {});
                }
            }
            if let Err(error) = item
                .set_text("检查更新…")
                .and_then(|_| item.set_enabled(true))
            {
                eprintln!("恢复更新菜单失败: {error}");
            }
        });
        Ok::<_, tauri::Error>(())
    };
    check(false)?;
    app.on_menu_event(move |_, event| {
        if event.id() != &id {
            return;
        }
        if let Err(error) = check(true) {
            eprintln!("检查更新失败: {error}");
        }
    });
    Ok(pending)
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

async fn check_update(
    window: &WebviewWindow,
    item: &MenuItem<Wry>,
    manual: bool,
) -> Result<Option<Pending>> {
    item.set_text("正在检查更新…")?;
    let mut update = match updater(window.app_handle())?.check().await {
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
            eprintln!("启动时检查更新失败: {error}");
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    anyhow::ensure!(
        update.download_url.scheme() == "https",
        "更新包必须使用 HTTPS"
    );
    let (_, sha) = update
        .version
        .split_once('+')
        .context("更新清单缺少提交 SHA")?;
    anyhow::ensure!(
        sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "无效的更新提交 SHA"
    );
    let (send, answer) = tokio::sync::oneshot::channel();
    window
        .dialog()
        .message(format!(
            "发现新构建 {}。下载并验证后将关闭 Ash、安装更新并重新启动。请先保存工作。",
            &sha[..8]
        ))
        .title("Ash Desktop 更新")
        .parent(window)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "更新并重启".into(),
            "稍后".into(),
        ))
        .show(move |yes| {
            let _ = send.send(yes);
        });
    if !answer.await? {
        return Ok(None);
    }
    item.set_text("正在下载并验证更新…")?;
    update.timeout = Some(Duration::from_secs(180));
    let bytes = update.download(|_, _| {}, || {}).await?;
    Ok(Some(Pending { update, bytes }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, path::PathBuf};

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
