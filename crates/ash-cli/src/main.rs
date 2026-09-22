mod input_history;
mod models;
mod modes;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "ash", about = "AI coding agent", version)]
struct Cli {
    /// Model to use (provider/model from ash.yaml)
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
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    init_logging(run_with_logs(&cli));
    modes::run(cli).await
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
        for flag in ["--protocol", "--base-url", "--max-context-tokens"] {
            assert!(Cli::try_parse_from(["ash", flag, "value"]).is_err());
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
}
