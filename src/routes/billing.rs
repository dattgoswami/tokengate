use std::sync::Arc;
use std::time::Instant;

use axum::{extract::State, Json};
use serde::Deserialize;
use tracing::instrument;

use crate::billing::engine;
use crate::domain::BillingResult;
use crate::error::BillingError;
use crate::routes::AppState;

#[derive(Debug, Deserialize)]
pub struct BillingRunRequest {
    pub billing_period: String, // "2024-01"
}

// Rayon must run in spawn_blocking to avoid blocking Tokio worker threads.

#[instrument(skip(state))]
pub async fn run_billing(
    State(state): State<AppState>,
    Json(req): Json<BillingRunRequest>,
) -> Result<Json<BillingResult>, BillingError> {
    let start = Instant::now();

    // Clone Arcs — cheap (pointer increment). Must be owned for 'static closure.
    let store = Arc::clone(&state.usage_store);
    let pricing = Arc::clone(&state.pricing);
    let period = req.billing_period.clone();

    let invoices = tokio::task::spawn_blocking(move || {
        // We are now on a blocking thread — NOT on the Tokio async pool.
        // Rayon par_iter() is safe to call here.
        engine::run(&store, &pricing, &period)
    })
    .await
    // JoinError: blocking task panicked (e.g., stack overflow in billing logic)
    .map_err(|e| BillingError::Internal(format!("billing task panicked: {e}")))?
    // BillingError: engine returned an error (unknown model, etc.)
    ?;

    let total_revenue = engine::total_revenue(&invoices);
    let duration_ms = start.elapsed().as_millis() as u64;

    tracing::info!(
        invoice_count = invoices.len(),
        duration_ms,
        total_revenue = %total_revenue,
        billing_period = %req.billing_period,
        "billing run complete"
    );

    Ok(Json(BillingResult {
        count: invoices.len(),
        total_revenue,
        billing_period: req.billing_period,
        duration_ms,
        invoices,
    }))
}
