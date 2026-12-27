use crate::Command;
use anyhow::Result;
use ash_app::{App, AppConfig};
use std::sync::Arc;
use tokio::io::AsyncBufReadExt;

pub async fn run(command: Command, config: AppConfig, mode: ash_app::ToolMode) -> Result<()> {
    let harness = ash_app::Harness::default()
        .plugin(ash_task::TaskPlugin)
        .plugin(ash_project_management::ProjectManagement)
        .plugin(ash_worktree::GitWorktree)
        .with_tool_mode(mode);
    let app = Arc::new(App::load_with_harness(config, harness).await?);
    let result = async {
        match command {
            Command::Web { host, port } => {
                let listener =
                    tokio::net::TcpListener::bind(ash_web::local_addr(&host, port)?).await?;
                println!("Ash web interface: http://{}", listener.local_addr()?);
                ash_web::serve(app.clone(), listener).await
            }
            Command::Run { prompt, .. } => run_print(app.clone(), prompt).await,
        }
    }
    .await;
    let shutdown = app.shutdown().await;
    result?;
    shutdown?;
    Ok(())
}
async fn read_prompt_line() -> Result<String> {
    let mut input = String::new();
    tokio::io::BufReader::new(tokio::io::stdin())
        .read_line(&mut input)
        .await?;
    if input.ends_with('\n') {
        input.pop();
        if input.ends_with('\r') {
            input.pop();
        }
    }
    Ok(input)
}
async fn run_print(app: Arc<App>, prompt: Option<String>) -> Result<()> {
    let input = match prompt {
        Some(prompt) => prompt,
        None => read_prompt_line().await?,
    };
    let input = ash_core::Input::from(input);
    input.validate()?;
    let project = app.create_project(std::env::current_dir()?, None).await?;
    crate::session::run(
        &app,
        project.id,
        input,
        std::io::stdout(),
        tokio::signal::ctrl_c(),
    )
    .await
}
