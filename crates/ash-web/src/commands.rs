use crate::WebState;
use ash_core::{ItemId, SessionId};
use axum::{
    extract::{Query, State},
    http::header,
    response::IntoResponse,
    Json,
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Identity {
    session_id: SessionId,
    item_id: ItemId,
}

pub(super) async fn preview(
    State(state): State<WebState>,
    Query(id): Query<Identity>,
) -> impl IntoResponse {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(state.app.command_preview(id.session_id, id.item_id)),
    )
}
