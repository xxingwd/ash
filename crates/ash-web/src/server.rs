use crate::{router_with_state, WebState};
use anyhow::{Context, Result};
use ash_app::{App, AppConfig, Harness, ToolMode};
use axum::{
    extract::Request,
    http::{header, uri::Authority, StatusCode},
    middleware::{self, Next},
    response::IntoResponse,
    serve::ListenerExt,
    Router,
};
use std::{
    future::Future,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// Product plugins shared by the Web hosts and non-interactive CLI.
pub fn product_harness(mode: ToolMode) -> Harness {
    Harness::default()
        .plugin(ash_task::TaskPlugin)
        .plugin(ash_project_management::ProjectManagement)
        .plugin(ash_worktree::GitWorktree)
        .with_tool_mode(mode)
}

pub enum Listen {
    /// The deployment controls access to this address.
    Network(SocketAddr),
    /// Only accept the bound loopback Host and an optional public proxy Host.
    Loopback {
        port: u16,
        proxy_host: Option<Authority>,
    },
}

/// A bound service owns the App until HTTP and live streams have stopped.
pub struct Server {
    listener: TcpListener,
    address: SocketAddr,
    app: Arc<App>,
    router: Router,
    shutdown: CancellationToken,
}

impl Server {
    pub async fn bind(config: AppConfig, mode: ToolMode, listen: Listen) -> Result<Self> {
        let address = match listen {
            Listen::Network(address) => address,
            Listen::Loopback { port, .. } => (Ipv4Addr::LOCALHOST, port).into(),
        };
        let listener = TcpListener::bind(address)
            .await
            .with_context(|| format!("bind Ash service on {address}"))?;
        let address = listener.local_addr()?;
        let app = Arc::new(App::load_or_initialize(config, product_harness(mode)).await?);
        tracing::info!(%address, "web server listening");
        let shutdown = CancellationToken::new();
        let mut router = router_with_state(WebState::new(app.clone(), shutdown.clone()));
        if let Listen::Loopback { proxy_host, .. } = listen {
            router = restrict_hosts(router, address, proxy_host);
        }
        Ok(Self {
            listener,
            address,
            app,
            router,
            shutdown,
        })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub async fn serve(self, stop: impl Future<Output = ()> + Send + 'static) -> Result<()> {
        let listener = self.listener.tap_io(|stream| {
            if let Err(error) = stream.set_nodelay(true) {
                tracing::warn!(%error, "cannot disable TCP buffering for interactive traffic");
            }
        });
        let graceful = self.shutdown.clone();
        let served = axum::serve(listener, self.router)
            .with_graceful_shutdown(async move {
                stop.await;
                graceful.cancel();
            })
            .await;
        self.shutdown.cancel();
        let stopped = self.app.shutdown().await;
        served.context("web server stopped")?;
        stopped?;
        Ok(())
    }
}

fn restrict_hosts(router: Router, address: SocketAddr, proxy: Option<Authority>) -> Router {
    let local = address.to_string();
    router.layer(middleware::from_fn(move |request: Request, next: Next| {
        let allowed = request
            .headers()
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|host| host == local || proxy.as_ref().is_some_and(|p| p == host));
        async move {
            if allowed {
                next.run(request).await
            } else {
                (StatusCode::FORBIDDEN, "unrecognized Host").into_response()
            }
        }
    }))
}
