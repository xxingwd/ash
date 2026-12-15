//! Explicit offline migration preflight and backup-first migration.
use std::{ffi::OsString, path::PathBuf, process::ExitCode};

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Inspect(PathBuf),
    Apply {
        directory: PathBuf,
        backup: PathBuf,
    },
    Export {
        directory: PathBuf,
        backup: PathBuf,
        candidate: PathBuf,
    },
}

fn command(
    args: impl IntoIterator<Item = OsString>,
    flat_candidate: bool,
) -> Result<Command, &'static str> {
    let mut args = args.into_iter();
    let mut directory = None;
    let mut backup = None;
    let mut apply = false;
    let mut candidate = None;
    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            if directory.is_some()
                || backup.is_some()
                || candidate.is_some()
                || apply
                || args.next().is_some()
            {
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
        } else if arg == "--candidate" && flat_candidate && candidate.is_none() {
            candidate = Some(
                args.next()
                    .filter(|v| !v.is_empty())
                    .ok_or("--candidate requires a new file path")?
                    .into(),
            );
        } else if arg == "--apply" && !flat_candidate && !apply {
            apply = true;
        } else if flat_candidate {
            return Err("expected --flat-candidate --data-dir <existing-directory> [--candidate <new-file> --backup <new-file>]");
        } else {
            return Err("expected --data-dir <existing-directory> [--apply --backup <new-file>]");
        }
    }
    let directory = directory.ok_or("--data-dir is required")?;
    if flat_candidate {
        return match (candidate, backup) {
            (None, None) => Ok(Command::Inspect(directory)),
            (Some(candidate), Some(backup)) => Ok(Command::Export {
                directory,
                candidate,
                backup,
            }),
            _ => Err("--candidate and --backup must be supplied together"),
        };
    }
    match (apply, backup) {
        (false, None) => Ok(Command::Inspect(directory)),
        (true, Some(backup)) => Ok(Command::Apply { directory, backup }),
        _ => Err("--apply and --backup must be supplied together"),
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1).peekable();
    let rollback = args.next_if(|arg| arg == "--rollback-45-to-43").is_some();
    let flat = !rollback && args.next_if(|arg| arg == "--flat-preview").is_some();
    let flat_candidate =
        !rollback && !flat && args.next_if(|arg| arg == "--flat-candidate").is_some();
    let item =
        !rollback && !flat && !flat_candidate && args.next_if(|arg| arg == "--to-v48").is_some();
    let result = match command(args, flat_candidate) {
        Ok(Command::Help) => {
            println!("ash-migrate [--rollback-45-to-43 | --flat-preview | --to-v48] --data-dir <existing-directory> [--apply --backup <new-file>]\n\nStop the Ash host and all other SQLite clients first. Default is a read-only migration preflight. --apply requires an explicit new backup path. Reports contain counts only; no work is resumed.\n\nash-migrate --flat-candidate --data-dir <existing-v47-directory> [--candidate <new-file> --backup <new-file>]\nPreflight v47 to Item or export two new files, without replacing the source.");
            return ExitCode::SUCCESS;
        }
        Ok(Command::Inspect(path)) if flat_candidate => {
            return render(ash_migrate::prepare_flat_candidate(&path, None));
        }
        Ok(Command::Export {
            directory,
            backup,
            candidate,
        }) => {
            return render(ash_migrate::prepare_flat_candidate(
                &directory,
                Some(ash_migrate::CandidateOutput {
                    candidate: &candidate,
                    backup: &backup,
                }),
            ));
        }
        Ok(Command::Inspect(path)) if item => ash_migrate::migrate_to_v48(&path, None),
        Ok(Command::Apply { directory, backup }) if item => {
            ash_migrate::migrate_to_v48(&directory, Some(&backup))
        }
        Ok(Command::Inspect(path)) if rollback => ash_migrate::rollback_45_to_43(&path, None),
        Ok(Command::Apply { directory, backup }) if rollback => {
            ash_migrate::rollback_45_to_43(&directory, Some(&backup))
        }
        Ok(Command::Inspect(path)) if flat => ash_migrate::migrate_flat_preview(&path, None),
        Ok(Command::Apply { directory, backup }) if flat => {
            ash_migrate::migrate_flat_preview(&directory, Some(&backup))
        }
        Ok(Command::Inspect(path)) => ash_migrate::inspect(&path),
        Ok(Command::Apply { directory, backup }) => ash_migrate::apply(&directory, &backup),
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    render(result)
}

fn render(result: Result<impl serde::Serialize, ash_migrate::InspectionError>) -> ExitCode {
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
            command(args(&["--data-dir", "/tmp/explicit"]), false).unwrap(),
            Command::Inspect("/tmp/explicit".into())
        );
        assert_eq!(
            command(
                args(&[
                    "--data-dir",
                    "/tmp/explicit",
                    "--apply",
                    "--backup",
                    "/tmp/backup"
                ]),
                false
            )
            .unwrap(),
            Command::Apply {
                directory: "/tmp/explicit".into(),
                backup: "/tmp/backup".into()
            }
        );
        assert_eq!(command(args(&["--help"]), false).unwrap(), Command::Help);
        for values in [
            vec![],
            vec!["--apply"],
            vec!["--data-dir"],
            vec!["--data-dir", ""],
            vec!["--data-dir", "/tmp/explicit", "--apply"],
            vec!["--data-dir", "x", "--backup", "b"],
            vec!["--help", "--data-dir", "x"],
        ] {
            assert!(command(args(&values), false).is_err());
        }
    }
}
