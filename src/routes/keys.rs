use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::domain::ApiKey;
use crate::error::KeyError;
use crate::routes::AppState;

#[derive(Debug, Deserialize)]
pub struct CreateKeyRequest {
    pub owner_id: String,
}

/// POST /v1/keys — create and register a new API key.
/// Public route — no auth required (bootstrap use case).
pub async fn create_key(
    State(state): State<AppState>,
    Json(req): Json<CreateKeyRequest>,
) -> impl IntoResponse {
    let key = ApiKey::new(req.owner_id);
    state.key_store.insert(key.clone());
    (StatusCode::CREATED, Json(key))
}

/// GET /v1/keys/:id — look up a key by its UUID.
pub async fn get_key(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<ApiKey>, KeyError> {
    state
        .key_store
        .find_by_id(&id)
        .map(Json)
        .ok_or(KeyError::NotFound(id))
}
