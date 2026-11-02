use crate::{ApiError, WebState};
use ash_core::{MessageId, PartId, SessionId};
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
    message_id: MessageId,
    part_id: PartId,
    position: u32,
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
        .attachment(id.session_id, id.message_id, id.part_id, id.position)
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
