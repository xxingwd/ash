#[cfg(windows)]
mod update;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    windows::run()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("Ash Desktop is available on Windows. Use ash web on this host.");
    std::process::ExitCode::FAILURE
}
