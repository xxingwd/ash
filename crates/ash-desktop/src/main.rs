#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod update;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    match windows::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            rfd::MessageDialog::new()
                .set_title("Ash Desktop")
                .set_description(format!("{error:#}"))
                .set_level(rfd::MessageLevel::Error)
                .show();
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("Ash Desktop is available on Windows. Use ash web on this host.");
    std::process::ExitCode::FAILURE
}
