use std::sync::Arc;

use axum::{extract::State, Json};

use crate::billing::engine;
use crate::domain::UsageSummary;
use crate::error::BillingError;
use crate::routes::AppState;

/// GET /v1/reports/summary — aggregate usage across all keys.
///
/// Uses spawn_blocking → Rayon (same pattern as billing/run).
/// compute_summary uses par_iter on the DashMap.
pub async fn usage_summary(
    State(state): State<AppState>,
) -> Result<Json<UsageSummary>, BillingError> {
    let store = Arc::clone(&state.usage_store);

    let summary = tokio::task::spawn_blocking(move || engine::compute_summary(&store))
        .await
        .map_err(|e| BillingError::Internal(format!("summary task panicked: {e}")))?;

    Ok(Json(summary))
}
