use anyhow::{Context, Result};
use ash_update::{Product, Update, Updater, Verified};
use parking_lot::Mutex;
use std::{process::Command, time::Duration};
use tauri::{ipc::Channel, Manager, State, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tokio::sync::{oneshot, Notify};

const FIRST_CHECK: Duration = Duration::from_secs(15);
const CHECK_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);
const RESTART_FOR_UPDATE: i32 = 42;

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
        sidebar.status = status;
        if let Some(channel) = &sidebar.channel {
            if let Err(error) = channel.send(sidebar.status.clone()) {
                eprintln!("显示更新状态失败: {error}");
            }
        }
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

pub struct Pending {
    updater: Updater,
    binary: Verified,
    restart: bool,
}

impl Pending {
    pub fn install(self) -> Result<()> {
        let exe = std::env::current_exe()?;
        self.updater.install(self.binary)?;
        if self.restart {
            Command::new(exe)
                .args(std::env::args_os().skip(1))
                .spawn()
                .context("已更新，请手动重新打开 Ash")?;
        }
        Ok(())
    }
}

pub fn run(desktop: tauri::App, window: WebviewWindow) -> Result<Option<Pending>> {
    let (send, mut pending) = oneshot::channel();
    let worker = tauri::async_runtime::spawn(async move {
        let updater = match Updater::new(Product::Desktop) {
            Ok(Some(updater)) => updater,
            Ok(None) => return,
            Err(error) => {
                eprintln!("初始化更新失败: {error:#}");
                return;
            }
        };
        tokio::time::sleep(FIRST_CHECK).await;
        let ui = window.state::<Desktop>();
        let binary = wait_for_download(&window, &ui, &updater).await;
        if send.send((updater, binary)).is_err() {
            return;
        }
        ui.show(Status::Ready);
        let message = "更新已通过验证。重启会停止本机运行中的任务，请先保存工作。也可以在下次正常退出时替换程序。";
        loop {
            match confirm(&window, message, "立即重启", "退出时更新").await {
                Ok(true) => {
                    window.app_handle().exit(RESTART_FOR_UPDATE);
                    return;
                }
                Ok(false) => {}
                Err(error) => show_error(&window, error),
            }
            ui.click.notified().await;
        }
    });

    let exit = desktop.run_return(|_, _| {});
    worker.abort();
    if exit != 0 && exit != RESTART_FOR_UPDATE {
        anyhow::bail!("桌面窗口异常退出，退出码 {exit}");
    }
    Ok(pending.try_recv().ok().map(|(updater, binary)| Pending {
        updater,
        binary,
        restart: exit == RESTART_FOR_UPDATE,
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

async fn wait_for_download(window: &WebviewWindow, ui: &Desktop, updater: &Updater) -> Verified {
    let mut available = None;
    loop {
        match updater.check().await {
            Ok(next) => {
                available = next;
                ui.show(if available.is_some() {
                    Status::Available
                } else {
                    Status::Hidden
                });
            }
            Err(error) => eprintln!("后台检查更新失败: {error:#}"),
        }
        let Some(update) = &available else {
            tokio::time::sleep(CHECK_INTERVAL).await;
            continue;
        };
        while tokio::time::timeout(CHECK_INTERVAL, ui.click.notified())
            .await
            .is_ok()
        {
            let message = format!(
                "发现新构建 {}。下载并验证后，可以立即重启或退出时更新。",
                update.short_commit()
            );
            match confirm(window, &message, "下载更新", "稍后").await {
                Ok(true) => match download(update, ui).await {
                    Ok(pending) => return pending,
                    Err(error) => {
                        ui.show(Status::Available);
                        show_error(window, error);
                    }
                },
                Ok(false) => {}
                Err(error) => show_error(window, error),
            }
        }
    }
}

async fn download(update: &Update<'_>, ui: &Desktop) -> Result<Verified> {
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
