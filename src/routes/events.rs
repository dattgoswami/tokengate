use axum::{extract::State, Extension, Json};
use serde::{Deserialize, Serialize};

use crate::domain::{ApiKey, UsageEvent};
use crate::error::IngestError;
use crate::routes::AppState;

#[derive(Debug, Deserialize)]
pub struct IngestRequest {
    pub events: Vec<UsageEvent>,
}

#[derive(Debug, Serialize)]
pub struct IngestResponse {
    pub accepted: usize,
}

/// POST /v1/events — ingest a batch of usage events.
///
/// Requires: Authorization: Bearer <key>
/// The auth middleware inserts the validated ApiKey into extensions before this runs.
pub async fn ingest_events(
    State(state): State<AppState>,
    Extension(key): Extension<ApiKey>,
    Json(req): Json<IngestRequest>,
) -> Result<Json<IngestResponse>, IngestError> {
    let count = state
        .ingester
        .ingest_batch(key.id.to_string(), req.events)
        .await?;

    Ok(Json(IngestResponse { accepted: count }))
}
