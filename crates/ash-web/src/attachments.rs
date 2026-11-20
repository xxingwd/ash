use crate::{ApiError, WebState};
use ash_core::{ItemId, SessionId};
use axum::{
    extract::{Query, State},
    http::header,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Identity {
    session_id: SessionId,
    item_id: ItemId,
    content_index: u64,
}
pub(super) async fn read(
    State(state): State<WebState>,
    Query(id): Query<Identity>,
) -> Result<Response, ApiError> {
    let permit = state
        .read_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::Unavailable("resource reads are busy".into()))?;
    let attachment = state
        .app
        .item_image(id.session_id, id.item_id, id.content_index)
        .await?;
    let bytes = axum::body::Bytes::from_owner(attachment.data);
    let stream =
        futures::stream::iter([Ok::<_, std::convert::Infallible>(bytes)]).map(move |item| {
            let _ = &permit;
            item
        });
    use futures::StreamExt;
    Ok((
        [
            (header::CONTENT_TYPE, attachment.media_type),
            (header::CACHE_CONTROL, "no-store".into()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
        ],
        axum::body::Body::from_stream(stream),
    )
        .into_response())
}
