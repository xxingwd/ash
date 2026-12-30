use anyhow::{Context, Result};
use ash_update::{Pending, Product, Update, Updater};
use parking_lot::Mutex;
use rfd::{AsyncMessageDialog, MessageButtons, MessageDialogResult, MessageLevel};
use std::{process::Command, time::Duration};
use tauri::{ipc::Channel, Manager, State, WebviewWindow};
use tokio::{sync::Notify, time};
use tokio_util::sync::CancellationToken;

const FIRST_CHECK: Duration = Duration::from_secs(15);
const CHECK_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);

#[derive(Clone, Default, serde::Serialize)]
#[serde(tag = "phase", content = "label", rename_all = "lowercase")]
pub enum Status {
    #[default]
    Hidden,
    Available,
    Downloading(String),
    Ready,
}

#[derive(Default)]
struct Sidebar {
    channel: Option<Channel<Status>>,
    status: Status,
}

#[derive(Default)]
pub struct Desktop {
    sidebar: Mutex<Sidebar>,
    click: Notify,
}

impl Desktop {
    fn show(&self, status: Status) {
        let mut sidebar = self.sidebar.lock();
        if let Some(channel) = &sidebar.channel {
            if let Err(error) = channel.send(status.clone()) {
                eprintln!("显示更新状态失败: {error}");
            }
        }
        sidebar.status = status;
    }
}

// Older remote clients keep their native frame until the custom controls mount.
#[tauri::command]
pub fn desktop_ready(
    window: WebviewWindow,
    desktop: State<'_, Desktop>,
    updates: Channel<Status>,
) -> tauri::Result<()> {
    let mut sidebar = desktop.sidebar.lock();
    updates.send(sidebar.status.clone())?;
    sidebar.channel = Some(updates);
    drop(sidebar);
    window.set_decorations(false)
}

#[tauri::command]
pub fn request_update(desktop: State<'_, Desktop>) {
    let sidebar = desktop.sidebar.lock();
    if matches!(sidebar.status, Status::Available | Status::Ready) {
        desktop.click.notify_one();
    }
}

pub struct OnExit {
    update: Pending,
    restart: bool,
}

impl OnExit {
    pub fn install(self) -> Result<()> {
        let exe = std::env::current_exe()?;
        self.update.install()?;
        if self.restart {
            Command::new(exe)
                .args(std::env::args_os().skip(1))
                .spawn()
                .context("已更新，请手动重新打开 Ash")?;
        }
        Ok(())
    }
}

pub fn run(desktop: tauri::App, window: WebviewWindow) -> Result<Option<OnExit>> {
    let stop = CancellationToken::new();
    let worker = tauri::async_runtime::spawn(watch(window, stop.clone()));
    let exit = desktop.run_return(|_, _| {});
    stop.cancel();
    let pending = tauri::async_runtime::block_on(worker)?;
    anyhow::ensure!(exit == 0, "桌面窗口异常退出，退出码 {exit}");
    Ok(pending)
}

async fn watch(window: WebviewWindow, stop: CancellationToken) -> Option<OnExit> {
    let updater = match Updater::new(Product::Desktop) {
        Ok(Some(updater)) => updater,
        Ok(None) => return None,
        Err(error) => {
            eprintln!("初始化更新失败: {error:#}");
            return None;
        }
    };
    let ui = window.state::<Desktop>();
    let pending = stop
        .run_until_cancelled(wait_for_download(&window, &ui, updater))
        .await?;
    ui.show(Status::Ready);
    let message = format!("构建 {} 已通过验证。重启会停止本机运行中的任务，请先保存工作。也可以在下次正常退出时替换程序。", pending.short_commit());
    let restart = stop
        .run_until_cancelled(async {
            while !confirm(&window, &message, "立即重启", "退出时更新").await {
                ui.click.notified().await;
            }
        })
        .await
        .is_some();
    if restart {
        window.app_handle().exit(0);
    }
    Some(OnExit {
        update: pending,
        restart,
    })
}

async fn wait_for_download(window: &WebviewWindow, ui: &Desktop, updater: Updater) -> Pending {
    let mut checks = time::interval_at(time::Instant::now() + FIRST_CHECK, CHECK_INTERVAL);
    checks.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut available = None;
    loop {
        tokio::select! {
            _ = checks.tick() => {
                match updater.check().await {
                    Ok(next) => {
                        available = next;
                        ui.show(if available.is_some() { Status::Available } else { Status::Hidden });
                    }
                    Err(error) => eprintln!("后台检查更新失败: {error:#}"),
                }
                continue;
            }
            _ = ui.click.notified() => {}
        }
        let Some(update) = &available else { continue };
        let message = format!(
            "发现新构建 {}。下载并验证后，可以立即重启或退出时更新。",
            update.short_commit()
        );
        if !confirm(window, &message, "下载更新", "稍后").await {
            continue;
        }
        match download(update, ui).await {
            Ok(pending) => return pending,
            Err(error) => {
                ui.show(Status::Available);
                AsyncMessageDialog::new()
                    .set_parent(window)
                    .set_level(MessageLevel::Error)
                    .set_title("Ash 更新失败")
                    .set_description(format!("{error:#}"))
                    .show()
                    .await;
            }
        }
    }
}

async fn confirm(window: &WebviewWindow, message: &str, yes: &str, later: &str) -> bool {
    AsyncMessageDialog::new()
        .set_parent(window)
        .set_title("Ash Desktop 更新")
        .set_description(message)
        .set_buttons(MessageButtons::OkCancelCustom(yes.into(), later.into()))
        .show()
        .await
        == MessageDialogResult::Custom(yes.into())
}

async fn download(update: &Update, ui: &Desktop) -> Result<Pending> {
    ui.show(Status::Downloading("下载中…".into()));
    let mut last = None;
    update
        .download(|received, total| {
            let progress = download_progress(received, total);
            if last != Some(progress) {
                let label = match progress {
                    Progress::Percent(n) => format!("下载 {n}%"),
                    Progress::Mib(n) => format!("{n} MiB"),
                };
                ui.show(Status::Downloading(label));
                last = Some(progress);
            }
        })
        .await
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_percentage_or_bytes_when_size_is_unknown() {
        assert_eq!(download_progress(120, Some(300)), Progress::Percent(40));
        assert_eq!(download_progress(101, Some(100)), Progress::Percent(100));
        assert_eq!(download_progress(2 << 20, None), Progress::Mib(2));
        assert_eq!(download_progress(1 << 20, Some(0)), Progress::Mib(1));
    }
}
