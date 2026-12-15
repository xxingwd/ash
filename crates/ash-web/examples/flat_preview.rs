//! Configured flat-session preview; never starts or migrates a legacy Store.
use anyhow::{ensure, Context};
use ash_app::{App, AppConfig, Models};
use ash_core::{ModelClient, ModelRequest, ModelStream, PreparedModelRequest, ProtocolError};
use futures::StreamExt;
use std::{
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const USAGE: &str = "usage: flat_preview <config-directory> <data-directory> <built-web-directory> [provider/model] [--resume] (ASH_PREVIEW_LISTEN=address:port)";

// Do not print upstream bodies, request data, or configuration secrets.
fn log_model_error(stage: &str, error: &ProtocolError) {
    let category = match error {
        ProtocolError::Auth { .. } => "authentication",
        ProtocolError::RateLimited { .. } => "rate limited",
        ProtocolError::Upstream { status, .. } => {
            eprintln!("model {stage}: upstream HTTP {status}");
            return;
        }
        ProtocolError::ContextLimit { .. } => "context limit",
        ProtocolError::Request(_) => "transport",
        ProtocolError::InvalidRequest(_) => "invalid request",
        ProtocolError::InvalidResponse(_) => "invalid response",
    };
    eprintln!("model {stage}: {category}");
}

struct PreviewModel(Arc<Models>);

impl ModelClient for PreviewModel {
    fn prepare(&self, request: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
        let prepared = ModelClient::prepare(self.0.as_ref(), request)
            .inspect_err(|error| log_model_error("prepare", error))?;
        let budget = prepared.budget_key().map(str::to_owned);
        let prefix = prepared.prompt_prefix().cloned();
        let mut preview = PreparedModelRequest::with_estimate(prepared.estimate(), move || {
            let stream = prepared
                .stream()
                .inspect_err(|error| log_model_error("start", error))?;
            Ok(Box::pin(stream.map(|event| {
                event.inspect_err(|error| log_model_error("stream", error))
            })))
        });
        if let Some(key) = budget {
            preview = preview.with_budget_key(key);
        }
        if let Some(prefix) = prefix {
            preview = preview.with_prompt_prefix(prefix);
        }
        Ok(preview)
    }

    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.prepare(request)?.stream()
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let config_dir = PathBuf::from(args.next().context(USAGE)?);
    let data_dir = PathBuf::from(args.next().context(USAGE)?);
    let dist = PathBuf::from(args.next().context(USAGE)?);
    let mut args = args.peekable();
    let model = args
        .next_if(|value| value != "--resume")
        .map(|value| value.into_string().map_err(|_| anyhow::anyhow!(USAGE)))
        .transpose()?;
    let resume = args.next_if(|value| value == "--resume").is_some();
    ensure!(args.next().is_none(), "{USAGE}");
    let models = Models::load(&AppConfig {
        data_dir: config_dir,
        model: None,
        profile: "default".into(),
        skill: None,
    })?;
    let route = match model {
        Some(route) => route,
        None => {
            models
                .choices("", &[])
                .into_iter()
                .next()
                .context("no configured model")?
                .id
        }
    };
    let context_window = models.context_window(&route)?;
    models.prepare(&route)?;
    let address = match std::env::var("ASH_PREVIEW_LISTEN") {
        Ok(value) => value
            .parse::<SocketAddr>()
            .context("parse ASH_PREVIEW_LISTEN as address:port")?,
        Err(std::env::VarError::NotPresent) => (Ipv4Addr::LOCALHOST, 0).into(),
        Err(error) => return Err(error).context("read ASH_PREVIEW_LISTEN"),
    };
    let listener = TcpListener::bind(address).await?;
    let app = Arc::new(
        App::start_flat_preview(
            data_dir,
            route.clone(),
            Arc::new(PreviewModel(models.clone())),
            context_window,
            models,
            resume,
        )
        .await?,
    );
    let stop = CancellationToken::new();
    let router = ash_web::model_router(app.clone(), &dist, stop.clone())?;
    println!("http://{}", listener.local_addr()?);
    println!("model: {route}");
    let closing = stop.clone();
    let served = axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            closing.cancel();
        })
        .await;
    stop.cancel();
    let settled = app.shutdown().await;
    served?;
    settled?;
    Ok(())
}
