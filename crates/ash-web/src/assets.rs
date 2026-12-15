use axum::{
    body::Bytes,
    handler::Handler,
    http::{header, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get, MethodRouter},
};

use tower_http::compression::{
    predicate::{NotForContentType, Predicate, SizeAbove},
    CompressionLayer,
};

include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));

const INDEX: &str = "/index.html";

pub(super) fn service<T: 'static>(handler: impl Handler<T, ()>) -> MethodRouter {
    let compress = SizeAbove::new(1024).and(NotForContentType::const_new("font/"));
    get(handler).layer(CompressionLayer::new().compress_when(compress))
}

pub(super) async fn asset(uri: Uri) -> Response {
    respond(uri, |path| {
        ASSETS
            .iter()
            .find(|(name, _, _)| *name == path)
            .map(|(_, mime, content)| (*mime, Bytes::from_static(content)))
    })
}

fn respond(uri: Uri, get: impl Fn(&str) -> Option<(&'static str, Bytes)>) -> Response {
    let request = uri.path();
    let entry = get(request).map(|asset| (request, asset)).or_else(|| {
        if request == "/api"
            || request.starts_with("/api/")
            || request.starts_with("/assets/")
            || request
                .rsplit('/')
                .next()
                .is_some_and(|segment| segment.contains('.'))
        {
            return None;
        }
        get(INDEX).map(|asset| (INDEX, asset))
    });
    let Some((path, (mime, content))) = entry else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let cache = if path.starts_with("/assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, cache),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CONTENT_SECURITY_POLICY, "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' data:; connect-src 'self'; frame-src http: https:; object-src 'none'; base-uri 'self'"),
        ],
        content,
    ).into_response()
}

/// An explicit, trusted build output loaded once; URIs never become filesystem paths.
pub(super) struct WebAssets(std::collections::HashMap<String, (&'static str, Bytes)>);

impl WebAssets {
    pub(super) fn load(root: &std::path::Path) -> anyhow::Result<Self> {
        use anyhow::{ensure, Context};
        let index = root.join("index.html");
        ensure!(
            std::fs::symlink_metadata(&index).is_ok_and(|meta| meta.is_file()),
            "expected a regular index.html in the explicit built asset directory: {}",
            root.display()
        );
        let mut assets = Self(Default::default());
        assets
            .collect(root, "")
            .with_context(|| format!("load flat build assets from {}", root.display()))?;
        Ok(assets)
    }

    fn collect(&mut self, directory: &std::path::Path, prefix: &str) -> anyhow::Result<()> {
        use anyhow::{ensure, Context};
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let name = entry.file_name();
            let name = name.to_str().context("non-UTF-8 build asset name")?;
            let url = format!("{prefix}/{name}");
            let path = entry.path();
            if kind.is_dir() {
                self.collect(&path, &url)?;
            } else {
                ensure!(
                    kind.is_file(),
                    "expected a regular build asset: {}",
                    path.display()
                );
                let mime = match path.extension().and_then(|ext| ext.to_str()) {
                    Some("html") => "text/html; charset=utf-8",
                    Some("js") => "text/javascript",
                    Some("css") => "text/css",
                    Some("woff2") => "font/woff2",
                    Some("svg") => "image/svg+xml",
                    Some("json") => "application/json",
                    _ => "text/plain; charset=utf-8",
                };
                self.0
                    .insert(url, (mime, Bytes::from(std::fs::read(path)?)));
            }
        }
        Ok(())
    }

    pub(super) fn response(&self, uri: Uri) -> Response {
        respond(uri, |path| self.0.get(path).cloned())
    }
}
