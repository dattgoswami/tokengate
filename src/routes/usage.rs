use axum::{
    extract::{Path, State},
    Json,
};
use uuid::Uuid;

use crate::domain::UsageBucket;
use crate::error::KeyError;
use crate::routes::AppState;

/// GET /v1/usage/:key_id — return accumulated usage for a given API key.
///
/// Returns the cloned UsageBucket — no reference is held through the DashMap lock.
pub async fn get_usage(
    State(state): State<AppState>,
    Path(key_id): Path<Uuid>,
) -> Result<Json<UsageBucket>, KeyError> {
    state
        .usage_store
        .get_usage(&key_id)
        .map(Json)
        .ok_or(KeyError::NotFound(key_id))
}
