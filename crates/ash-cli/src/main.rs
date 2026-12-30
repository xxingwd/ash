mod modes;
mod session;

use clap::{CommandFactory, Parser, Subcommand};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "ash", about = "AI coding agent", version = option_env!("ASH_BUILD_COMMIT").unwrap_or("dev"))]
struct Cli {
    /// Check for a new binary and update this executable, then exit
    #[arg(long, global = true)]
    update: bool,

    /// Install without asking for confirmation
    #[arg(long, global = true, requires = "update")]
    yes: bool,
    /// Model to use (provider/model from model.yaml)
    #[arg(short, long, global = true)]
    model: Option<String>,

    /// Directory for configuration and SQLite data (default: ~/.ash)
    #[arg(long, global = true)]
    data_dir: Option<std::path::PathBuf>,

    /// How models access tools (direct, code-mode, code-mode-only)
    #[arg(long, global = true, default_value = "code-mode-only", value_parser = parse_tool_mode)]
    tool_mode: ash_app::ToolMode,

    /// Skill to activate
    #[arg(short, long, global = true)]
    skill: Option<String>,

    #[arg(
        long,
        global = true,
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
        host: std::net::IpAddr,

        /// TCP port; use 0 to let the operating system select one
        #[arg(short, long, default_value_t = 8080)]
        port: u16,
    },
}

fn parse_tool_mode(value: &str) -> Result<ash_app::ToolMode, &'static str> {
    use ash_app::ToolMode;
    match value {
        "direct" => Ok(ToolMode::Direct),
        "code-mode" => Ok(ToolMode::CodeMode),
        "code-mode-only" => Ok(ToolMode::CodeModeOnly),
        _ => Err("expected direct, code-mode or code-mode-only"),
    }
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
    if cli.update {
        return tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(update(cli.yes));
    }
    let Some(command) = cli.command else {
        Cli::command().print_help()?;
        println!();
        return Ok(());
    };
    init_logging(run_with_logs(&command));
    let config = ash_app::AppConfig {
        data_dir: cli.data_dir.unwrap_or_else(ash_core::ash_data_dir),
        model: cli.model,
        profile: cli.profile,
        skill: cli.skill,
    };
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(modes::run(command, config, cli.tool_mode))
}

async fn update(yes: bool) -> anyhow::Result<()> {
    use std::io::{self, IsTerminal, Write};

    let updater = ash_update::Updater::new(ash_update::Product::Cli)?
        .ok_or_else(|| anyhow::anyhow!("本地开发构建不支持自更新"))?;
    let Some(update) = updater.check().await? else {
        println!("当前已是最新构建");
        return Ok(());
    };
    let commit = update.short_commit();
    if !yes {
        anyhow::ensure!(
            io::stdin().is_terminal(),
            "发现新构建 {commit}，非交互更新请使用 --update --yes"
        );
        print!("更新到 {commit}？[y/N] ");
        io::stdout().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            return Ok(());
        }
    }
    println!("正在下载并验证 {commit}…");
    let pending = update.download(|_, _| {}).await?;
    let commit = pending.short_commit().to_owned();
    pending.install()?;
    println!("已更新到 {commit}，下次启动生效");
    Ok(())
}

const fn run_with_logs(command: &Command) -> bool {
    matches!(command, Command::Run { log: true, .. })
}

// Dependency debug logs may include raw MCP frames or HTTP metadata.
const DEBUG_FILTER: &str = "error,ash_agent=debug,ash_app=debug,ash_cli=debug,ash_core=debug,ash_protocol=debug,ash_tools=debug,ash_web=debug";

/// `RUST_LOG` always wins; without it, `ash run --log` enables Ash's
/// structural diagnostics, not dependency protocol/body logging.
fn init_logging(enabled: bool) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        if enabled {
            EnvFilter::new(DEBUG_FILTER)
        } else {
            EnvFilter::new("error")
        }
    });
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .with_target(false)
        .init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_debug_filter_excludes_raw_dependency_protocol_logs() {
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(EnvFilter::new(DEBUG_FILTER))
            .with_writer(std::io::sink)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            assert!(tracing::enabled!(target: "ash_app::execution", tracing::Level::DEBUG));
            assert!(tracing::enabled!(target: "ash_agent::engine", tracing::Level::DEBUG));
            assert!(tracing::enabled!(target: "ash_protocol::sse", tracing::Level::DEBUG));
            assert!(!tracing::enabled!(target: "rmcp::transport::async_rw", tracing::Level::DEBUG));
            assert!(!tracing::enabled!(target: "reqwest", tracing::Level::DEBUG));
        });
    }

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
    fn tool_mode_defaults_to_code_only_and_is_global() {
        use ash_app::ToolMode;
        for args in [vec!["ash", "web"], vec!["ash", "run", "test"]] {
            assert_eq!(
                Cli::try_parse_from(args).unwrap().tool_mode,
                ToolMode::CodeModeOnly
            );
        }
        assert_eq!(
            Cli::try_parse_from(["ash", "web", "--tool-mode", "direct"])
                .unwrap()
                .tool_mode,
            ToolMode::Direct
        );
        assert_eq!(
            Cli::try_parse_from(["ash", "--tool-mode", "code-mode", "run", "test"])
                .unwrap()
                .tool_mode,
            ToolMode::CodeMode
        );
        assert_eq!(
            Cli::try_parse_from(["ash", "web", "--tool-mode", "code-mode-only"])
                .unwrap()
                .tool_mode,
            ToolMode::CodeModeOnly
        );
        assert!(Cli::try_parse_from(["ash", "--tool-mode", "other"]).is_err());
    }

    #[test]
    fn data_directory_is_explicit_and_global() {
        let cli = Cli::try_parse_from(["ash", "web", "--data-dir", "new-data"]).unwrap();
        assert_eq!(cli.data_dir, Some(std::path::PathBuf::from("new-data")));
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
        assert_eq!(
            Cli::try_parse_from(["ash", "run", "--profile", "review", "inspect"])
                .unwrap()
                .profile,
            "review"
        );
        assert_eq!(
            Cli::try_parse_from(["ash", "run", "--skill", "refactoring", "inspect"])
                .unwrap()
                .skill
                .as_deref(),
            Some("refactoring")
        );
    }

    #[test]
    fn run_subcommand_parses_with_log_flag() {
        let cli = Cli::try_parse_from(["ash", "run", "inspect this", "--log"]).unwrap();
        let command = cli.command.unwrap();
        assert!(matches!(
            &command,
            Command::Run {
                prompt: Some(prompt),
                log: true
            } if prompt == "inspect this"
        ));
        assert!(run_with_logs(&command));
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
        assert!(
            matches!(cli.command, Some(Command::Web { host, port: 0 }) if host == std::net::Ipv4Addr::UNSPECIFIED)
        );
        assert!(Cli::try_parse_from(["ash", "web", "--host", "localhost"]).is_err());
    }
}
