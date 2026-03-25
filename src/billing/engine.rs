use std::sync::Arc;

use rayon::prelude::*;
use rust_decimal::Decimal;
use tracing::instrument;

use chrono::Utc;

use crate::config::PricingConfig;
use crate::domain::{Invoice, UsageSummary};
use crate::error::BillingError;
use crate::pricing::Priceable;
use crate::store::UsageStore;

// ── run ───────────────────────────────────────────────────────────────────────
//
// MUST be called inside tokio::task::spawn_blocking.
// par_iter() on a DashMap blocks threads (Rayon's thread pool, not Tokio's).
// Calling par_iter() directly from an async fn blocks the Tokio worker thread
// pool — a latent deadlock under load that only surfaces in production.
//
// The par_iter() requires `dashmap = { features = ["rayon"] }` in Cargo.toml.
// Without the feature flag: `error[E0599]: no method named 'par_iter' found`.
// The compiler does NOT mention the missing feature flag in the error.

#[instrument(skip(store, pricing), fields(account_count = store.len()))]
pub fn run(
    store: &Arc<UsageStore>,
    pricing: &Arc<PricingConfig>,
    period: &str,
) -> Result<Vec<Invoice>, BillingError> {
    // par_iter() returns a parallel iterator of Ref<ApiKeyId, UsageBucket> guards.
    // Each Ref holds a read lock on ONE shard — concurrent across shards.
    // Rayon workers on different shards do not contend with each other.
    let invoices: Vec<Invoice> = store
        .usage
        .par_iter()
        .filter_map(|entry| {
            let key_id = *entry.key();
            let bucket = entry.value();

            // Use Priceable::compute_line_item — returns None for unknown models,
            // which filter_map converts to "skip this entry".
            // In production: emit a metric here for unknown model names.
            let line_item = bucket.compute_line_item(pricing)?;
            let total_cost = line_item.subtotal;

            Some(Invoice {
                api_key_id: key_id,
                billing_period: period.to_string(),
                total_cost,
                line_items: vec![line_item],
                generated_at: Utc::now(),
            })
        })
        .collect();
    // All Ref guards dropped here — shard read locks released

    tracing::info!(
        count = invoices.len(),
        period,
        "billing engine: invoices computed"
    );

    Ok(invoices)
}

// ── total_revenue ─────────────────────────────────────────────────────────────
//
// Parallel reduce over invoices.
// reduce(identity_fn, combining_fn):
//   - identity_fn called once per Rayon thread to init that thread's accumulator
//   - combining_fn merges partial results from different threads
// Decimal::ZERO is the correct additive identity: x + ZERO == x.

pub fn total_revenue(invoices: &[Invoice]) -> Decimal {
    invoices
        .par_iter()
        .map(|inv| inv.total_cost)
        .reduce(|| Decimal::ZERO, |a, b| a + b)
}

// ── compute_summary ───────────────────────────────────────────────────────────

pub fn compute_summary(store: &Arc<UsageStore>) -> UsageSummary {
    let total_keys = store.len();

    let (total_input, total_output) = store
        .usage
        .par_iter()
        .map(|entry| {
            let b = entry.value();
            (b.input_tokens, b.output_tokens)
        })
        .reduce(
            || (0u64, 0u64),
            |(a_in, a_out), (b_in, b_out)| (a_in + b_in, a_out + b_out),
        );

    let mut consumers: Vec<(uuid::Uuid, u64)> = store
        .usage
        .par_iter()
        .map(|entry| {
            (
                *entry.key(),
                entry.value().input_tokens + entry.value().output_tokens,
            )
        })
        .collect();

    consumers.par_sort_unstable_by(|a, b| b.1.cmp(&a.1));
    consumers.truncate(10);

    UsageSummary {
        total_keys,
        total_input_tokens: total_input,
        total_output_tokens: total_output,
        top_consumers: consumers,
    }
}
