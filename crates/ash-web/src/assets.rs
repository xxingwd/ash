use axum::{
    http::{header, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};

include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));

pub(super) async fn asset(method: Method, uri: Uri) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let path = uri.path();
    let entry = ASSETS
        .iter()
        .find(|(name, _, _)| *name == path)
        .or_else(|| {
            if path == "/api"
                || path.starts_with("/api/")
                || path.starts_with("/assets/")
                || path
                    .rsplit('/')
                    .next()
                    .is_some_and(|segment| segment.contains('.'))
            {
                return None;
            }
            ASSETS.iter().find(|(name, _, _)| *name == "/index.html")
        });
    let Some((path, mime, content)) = entry else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let cache = if path.starts_with("/assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        [
            (header::CONTENT_TYPE, *mime),
            (header::CACHE_CONTROL, cache),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CONTENT_SECURITY_POLICY, "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' data:; connect-src 'self'; frame-src http: https:; object-src 'none'; base-uri 'self'"),
        ],
        *content,
    ).into_response()
}
