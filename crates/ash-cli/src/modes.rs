use crate::Command;
use anyhow::Result;
use ash_app::{App, AppConfig};
use ash_web::{Listen, Server};
use tokio::io::AsyncBufReadExt;

pub async fn run(command: Command, config: AppConfig, mode: ash_app::ToolMode) -> Result<()> {
    match command {
        Command::Web { host, port } => {
            let listen = Listen::Network((host, port).into());
            let server = Server::bind(config, mode, listen).await?;
            println!("Ash web interface: http://{}", server.address());
            server
                .serve(async {
                    if let Err(error) = tokio::signal::ctrl_c().await {
                        eprintln!("Cannot listen for Ctrl-C: {error}");
                    }
                })
                .await
        }
        Command::Run { prompt, .. } => {
            let app = App::load_with_harness(config, ash_web::product_harness(mode)).await?;
            let result = run_print(&app, prompt).await;
            let shutdown = app.shutdown().await;
            result?;
            shutdown?;
            Ok(())
        }
    }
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

async fn run_print(app: &App, prompt: Option<String>) -> Result<()> {
    let input = match prompt {
        Some(prompt) => prompt,
        None => read_prompt_line().await?,
    };
    let input = ash_core::Input::from(input);
    input.validate()?;
    let project = app.create_project(std::env::current_dir()?, None).await?;
    crate::session::run(
        app,
        project.id,
        input,
        std::io::stdout(),
        tokio::signal::ctrl_c(),
    )
    .await
}
