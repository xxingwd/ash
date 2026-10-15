mod input_history;
mod modes;

use clap::{Parser, Subcommand};
use cli_updater::{Config, StartAction, Updater};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "ash", about = "AI coding agent", version = env!("CLI_BUILD_VERSION"))]
struct Cli {
    /// Check and install the newest published build, then exit
    #[arg(long, global = true)]
    update: bool,

    /// Install without asking for confirmation
    #[arg(long, global = true, requires = "update")]
    yes: bool,
    /// Model to use (provider/model from model.yaml)
    #[arg(short, long, global = true)]
    model: Option<String>,

    /// Skill to activate
    #[arg(short, long)]
    skill: Option<String>,

    #[arg(
        long,
        default_value = "default",
        help = "Agent role: default, explore, or review"
    )]
    profile: String,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run one non-interactive request and print the reply
    Run {
        /// Prompt; reads one line from stdin when omitted
        prompt: Option<String>,

        /// Print debug logs to stderr while running
        #[arg(long)]
        log: bool,
    },
    /// Serve the local web interface and API
    Web {
        /// Address to bind, such as 127.0.0.1 or 0.0.0.0
        #[arg(long, default_value = "0.0.0.0")]
        host: String,

        /// TCP port; use 0 to let the operating system select one
        #[arg(short, long, default_value_t = 8080)]
        port: u16,
    },
}

impl Cli {
    fn validate(&self) -> Result<(), clap::Error> {
        if self.update && self.command.is_some() {
            return Err(clap::Error::raw(
                clap::error::ErrorKind::ArgumentConflict,
                "--update cannot be combined with a business subcommand",
            ));
        }
        Ok(())
    }
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    if let Err(error) = cli.validate() {
        error.exit();
    }
    let updater = updater();
    if cli.update {
        updater?.update_with_prompt(cli.yes)?;
        return Ok(());
    }
    let updater = if cli.command.is_none() && !env!("CLI_BUILD_COMMIT").is_empty() {
        match updater {
            Ok(updater) => match updater.before_start() {
                Ok(StartAction::RestartRequired) => return Ok(()),
                Ok(StartAction::Continue) => Some(updater),
                Err(error) => {
                    eprintln!("Update failed: {error}; continuing with the installed build.");
                    Some(updater)
                }
            },
            Err(_) => None,
        }
    } else {
        None
    };
    init_logging(run_with_logs(&cli));
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(modes::run(cli, updater))
}

fn updater() -> Result<Updater, cli_updater::Error> {
    let mut config = Config::new(
        "ash",
        Some(env!("CLI_BUILD_COMMIT")),
        "https://github.com/xxingwd/ash/releases/download/main/update.json",
    );
    config.target = env!("CLI_BUILD_TARGET").into();
    Updater::new(config)
}

const fn run_with_logs(cli: &Cli) -> bool {
    matches!(&cli.command, Some(Command::Run { log: true, .. }))
}

/// `RUST_LOG` always wins; without it, `ash run --log` raises the default level
/// to debug so request/retry steps are visible, and everything else stays
/// quiet unless something is actually wrong.
fn init_logging(enabled: bool) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        if enabled {
            EnvFilter::new("debug")
        } else {
            EnvFilter::new("error")
        }
    });
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_requires_explicit_yes_and_excludes_business_subcommands() {
        assert!(Cli::try_parse_from(["ash", "--yes"]).is_err());
        let cli = Cli::try_parse_from(["ash", "--update", "--yes"]).unwrap();
        assert!(cli.update && cli.yes && cli.validate().is_ok());
        for args in [
            vec!["ash", "--update", "run", "inspect"],
            vec!["ash", "web", "--update"],
        ] {
            assert!(Cli::try_parse_from(args).unwrap().validate().is_err());
        }
    }

    #[test]
    fn help_and_version_exit_during_argument_parsing() {
        for (flag, kind) in [
            ("--help", clap::error::ErrorKind::DisplayHelp),
            ("--version", clap::error::ErrorKind::DisplayVersion),
        ] {
            assert_eq!(
                Cli::try_parse_from(["ash", flag]).err().unwrap().kind(),
                kind
            );
        }
    }

    #[test]
    fn model_selection_works_before_and_after_run() {
        for args in [
            vec!["ash", "-m", "gateway/coding", "run", "inspect"],
            vec!["ash", "run", "--model", "gateway/coding", "inspect"],
        ] {
            assert_eq!(
                Cli::try_parse_from(args).unwrap().model.as_deref(),
                Some("gateway/coding")
            );
        }
    }

    #[test]
    fn profile_defaults_and_explicit_role_are_parsed() {
        assert_eq!(Cli::try_parse_from(["ash"]).unwrap().profile, "default");
        assert_eq!(
            Cli::try_parse_from(["ash", "--profile", "review", "run", "inspect"])
                .unwrap()
                .profile,
            "review"
        );
    }

    #[test]
    fn run_subcommand_parses_with_log_flag() {
        let cli = Cli::try_parse_from(["ash", "run", "inspect this", "--log"]).unwrap();
        assert!(matches!(
            &cli.command,
            Some(Command::Run {
                prompt: Some(prompt),
                log: true
            }) if prompt == "inspect this"
        ));
        assert!(run_with_logs(&cli));
    }

    #[test]
    fn run_subcommand_reads_stdin_when_prompt_is_omitted() {
        let cli = Cli::try_parse_from(["ash", "run"]).unwrap();
        assert!(matches!(
            &cli.command,
            Some(Command::Run {
                prompt: None,
                log: false
            })
        ));
    }

    #[test]
    fn web_subcommand_defaults_to_all_interfaces_and_accepts_dynamic_port() {
        let cli = Cli::try_parse_from(["ash", "web", "--port", "0"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Web { host, port: 0 }) if host == "0.0.0.0"));
    }
}
