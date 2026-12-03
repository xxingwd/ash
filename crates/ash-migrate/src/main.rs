//! Explicit offline migration preflight and backup-first migration.
use std::{ffi::OsString, path::PathBuf, process::ExitCode};

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Inspect(PathBuf),
    Apply { directory: PathBuf, backup: PathBuf },
}

fn command(args: impl IntoIterator<Item = OsString>) -> Result<Command, &'static str> {
    let mut args = args.into_iter();
    let mut directory = None;
    let mut backup = None;
    let mut apply = false;
    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            if directory.is_some() || backup.is_some() || apply || args.next().is_some() {
                return Err("--help cannot be combined with other arguments");
            }
            return Ok(Command::Help);
        } else if arg == "--data-dir" && directory.is_none() {
            directory = Some(
                args.next()
                    .filter(|v| !v.is_empty())
                    .ok_or("--data-dir requires a path")?
                    .into(),
            );
        } else if arg == "--backup" && backup.is_none() {
            backup = Some(
                args.next()
                    .filter(|v| !v.is_empty())
                    .ok_or("--backup requires a new file path")?
                    .into(),
            );
        } else if arg == "--apply" && !apply {
            apply = true;
        } else {
            return Err("expected --data-dir <existing-directory> [--apply --backup <new-file>]");
        }
    }
    let directory = directory.ok_or("--data-dir is required")?;
    match (apply, backup) {
        (false, None) => Ok(Command::Inspect(directory)),
        (true, Some(backup)) => Ok(Command::Apply { directory, backup }),
        _ => Err("--apply and --backup must be supplied together"),
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1).peekable();
    let rollback = args.next_if(|arg| arg == "--rollback-45-to-43").is_some();
    let result = match command(args) {
        Ok(Command::Help) => {
            println!("ash-migrate [--rollback-45-to-43] --data-dir <existing-directory> [--apply --backup <new-file>]\n\nStop the Ash host and all other SQLite clients first. Default is a read-only migration preflight. --apply requires an explicit new backup path. Reports contain counts only; no work is resumed.");
            return ExitCode::SUCCESS;
        }
        Ok(Command::Inspect(path)) if rollback => ash_migrate::rollback_45_to_43(&path, None),
        Ok(Command::Apply { directory, backup }) if rollback => {
            ash_migrate::rollback_45_to_43(&directory, Some(&backup))
        }
        Ok(Command::Inspect(path)) => ash_migrate::inspect(&path),
        Ok(Command::Apply { directory, backup }) => ash_migrate::apply(&directory, &backup),
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(report) => match serde_json::to_string_pretty(&report) {
            Ok(json) => {
                println!("{json}");
                ExitCode::SUCCESS
            }
            Err(_) => {
                eprintln!("could not serialize the migration report");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("migration failed: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requires_explicit_directory_and_backup_for_apply() {
        let args = |values: &[&str]| values.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            command(args(&["--data-dir", "/tmp/explicit"])).unwrap(),
            Command::Inspect("/tmp/explicit".into())
        );
        assert_eq!(
            command(args(&[
                "--data-dir",
                "/tmp/explicit",
                "--apply",
                "--backup",
                "/tmp/backup"
            ]))
            .unwrap(),
            Command::Apply {
                directory: "/tmp/explicit".into(),
                backup: "/tmp/backup".into()
            }
        );
        assert_eq!(command(args(&["--help"])).unwrap(), Command::Help);
        for values in [
            vec![],
            vec!["--apply"],
            vec!["--data-dir"],
            vec!["--data-dir", ""],
            vec!["--data-dir", "/tmp/explicit", "--apply"],
            vec!["--data-dir", "x", "--backup", "b"],
            vec!["--help", "--data-dir", "x"],
        ] {
            assert!(command(args(&values)).is_err());
        }
    }
}
