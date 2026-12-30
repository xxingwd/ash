use crate::update::{self, Pending};
use anyhow::{bail, Context, Result};
use ash_app::{AppConfig, ToolMode};
use ash_web::{Listen, Server};
use clap::Parser;
use std::path::PathBuf;
use tauri::{
    http::uri::Authority, ipc::CapabilityBuilder, Manager, Url, WebviewUrl, WebviewWindowBuilder,
};
use tokio::runtime::Runtime;
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(name = "ash-desktop", about = "Ash Desktop", version = option_env!("ASH_BUILD_COMMIT").unwrap_or("dev"))]
struct Args {
    /// Directory for configuration and SQLite data (default: ~/.ash)
    #[arg(long, conflicts_with = "connect")]
    data_dir: Option<PathBuf>,

    /// Local HTTP port. Use 0 for an ephemeral port.
    #[arg(long, default_value_t = 8787, conflicts_with = "connect")]
    port: u16,

    /// Allow this Host header from an authenticated HTTPS reverse proxy
    #[arg(long, conflicts_with = "connect", value_parser = proxy_host)]
    proxy_host: Option<Authority>,

    /// Open an existing Ash service by URL
    #[arg(long, value_parser = service_url)]
    connect: Option<Url>,
}

fn proxy_host(value: &str) -> Result<Authority> {
    let host: Authority = value.parse().context("invalid proxy host")?;
    if value.contains('@') || host.host().is_empty() {
        bail!("proxy host must be a hostname or IP address with an optional port");
    }
    Ok(host)
}

fn service_url(value: &str) -> Result<Url> {
    let url = Url::parse(value).context("invalid Ash service URL")?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
        bail!("Ash service URL must use HTTPS or loopback HTTP");
    }
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("use an Ash service origin such as https://ash.example.com");
    }
    Ok(url)
}

pub fn run() -> Result<()> {
    let args = Args::parse();
    if args.port == 0 && args.proxy_host.is_some() {
        bail!("a reverse proxy requires a fixed local port");
    }
    let desktop = tauri::Builder::default()
        .manage(update::Desktop::default())
        .invoke_handler(tauri::generate_handler![
            update::desktop_ready,
            update::request_update
        ])
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .build(tauri::generate_context!())
        .context("initialize Ash Desktop")?;
    let pending = match args.connect {
        Some(url) => run_window(desktop, url)?,
        None => run_local(desktop, args)?,
    };
    // On Windows the installer exits the process, so first drain the local service.
    if let Some(pending) = pending {
        pending.install()?;
    }
    Ok(())
}

fn run_window(desktop: tauri::App, url: Url) -> Result<Option<Pending>> {
    // Grant window controls only to the selected Ash origin. Installer, shell and
    // filesystem permissions never cross the IPC boundary.
    desktop.add_capability(
        CapabilityBuilder::new("ash-window")
            .window("main")
            .local(false)
            .remote(format!("{}/*", url.origin().ascii_serialization()))
            .permission("allow-desktop")
            .permission("core:window:allow-start-dragging")
            .permission("core:window:allow-internal-toggle-maximize")
            .permission("core:window:allow-toggle-maximize")
            .permission("core:window:allow-is-maximized")
            .permission("core:window:allow-minimize")
            .permission("core:window:allow-close"),
    )?;
    let window = WebviewWindowBuilder::new(&desktop, "main", WebviewUrl::External(url))
        .title("Ash Desktop")
        .inner_size(1280.0, 840.0)
        .min_inner_size(360.0, 440.0)
        .build()
        .context("open Ash Desktop window")?;
    update::run(desktop, window)
}

fn run_local(desktop: tauri::App, args: Args) -> Result<Option<Pending>> {
    let runtime = Runtime::new().context("start Ash runtime")?;
    let mut config = AppConfig::default();
    if let Some(directory) = args
        .data_dir
        .or_else(|| std::env::var_os("ASH_DESKTOP_DATA_DIR").map(PathBuf::from))
    {
        config.data_dir = directory;
    }
    let listen = Listen::Loopback {
        port: args.port,
        proxy_host: args.proxy_host,
    };
    let service = runtime.block_on(Server::bind(config, ToolMode::CodeModeOnly, listen))?;
    let address = service.address();

    let shutdown = CancellationToken::new();
    let handle = desktop.handle().clone();
    let signal = shutdown.clone();
    let server = runtime.spawn(async move {
        let result = service.serve(signal.clone().cancelled_owned()).await;
        if result.is_err() && !signal.is_cancelled() {
            let exit = handle.clone();
            let _ = handle.run_on_main_thread(move || exit.exit(1));
        }
        result
    });

    let window = Url::parse(&format!("http://{address}/"))
        .context("parse local service URL")
        .and_then(|url| run_window(desktop, url));
    shutdown.cancel();
    let stopped = runtime.block_on(server).context("join Ash web service")?;
    stopped?;
    window
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_accepts_only_service_origins_and_no_local_options() {
        for url in [
            "http://127.0.0.1:8080",
            "http://[::1]:8080",
            "https://ash.example.test",
        ] {
            assert!(Args::try_parse_from(["ash-desktop", "--connect", url]).is_ok());
        }
        for url in [
            "http://ash.example.test",
            "https://user@ash.example.test",
            "https://ash.example.test/path",
        ] {
            assert!(service_url(url).is_err());
        }
        for flag in ["--port", "--data-dir", "--proxy-host"] {
            assert!(Args::try_parse_from([
                "ash-desktop",
                "--connect",
                "https://ash.example.test",
                flag,
                "8080"
            ])
            .is_err());
        }
    }
}
