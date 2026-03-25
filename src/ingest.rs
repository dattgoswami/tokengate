use std::sync::Arc;

use tokio::sync::mpsc;
use tracing::{info, instrument, warn};

use crate::domain::UsageEvent;
use crate::error::IngestError;
use crate::rate_limit::TokenBucket;
use crate::store::UsageStore;

const MAX_BATCH_SIZE: usize = 1000;

// ── EventIngester ─────────────────────────────────────────────────────────────
//
// The sender handle. Cheap to clone — mpsc::Sender clones share the same queue.
// Used by every HTTP handler that receives events.

#[derive(Clone)]
pub struct EventIngester {
    tx: mpsc::Sender<Vec<UsageEvent>>,
    /// Public so `main.rs` can clone the Arc for the refill loop spawn.
    pub rate_limiter: Arc<TokenBucket>,
}

impl EventIngester {
    pub fn new(tx: mpsc::Sender<Vec<UsageEvent>>, rate_limiter: Arc<TokenBucket>) -> Self {
        Self { tx, rate_limiter }
    }

    /// Validate, rate-limit, and enqueue a batch of events.
    ///
    /// Backpressure: `tx.send().await` suspends if the channel is full (bounded).
    /// This propagates backpressure from the accumulator to the HTTP layer.
    #[instrument(skip(self, events), fields(batch_size = events.len()))]
    pub async fn ingest_batch(
        &self,
        api_key_id: String,
        events: Vec<UsageEvent>,
    ) -> Result<usize, IngestError> {
        if events.len() > MAX_BATCH_SIZE {
            return Err(IngestError::BatchTooLarge {
                count: events.len(),
                limit: MAX_BATCH_SIZE,
            });
        }

        let token_cost = events.len() as u64;
        if !self.rate_limiter.try_consume(token_cost) {
            return Err(IngestError::RateLimited(api_key_id));
        }

        let count = events.len();
        self.tx
            .send(events)
            .await
            .map_err(|_| IngestError::ChannelClosed)?;

        Ok(count)
    }
}

// ── UsageAccumulator ──────────────────────────────────────────────────────────
//
// Single background task that owns the Receiver.
// Applies each event batch to the DashMap — no heavy computation here.
// DashMap shard locking handles concurrent reads from billing/usage handlers.

pub struct UsageAccumulator {
    rx: mpsc::Receiver<Vec<UsageEvent>>,
    store: Arc<UsageStore>,
}

impl UsageAccumulator {
    pub fn new(rx: mpsc::Receiver<Vec<UsageEvent>>, store: Arc<UsageStore>) -> Self {
        Self { rx, store }
    }

    pub async fn run(mut self) {
        info!("UsageAccumulator started");
        let mut total_events: u64 = 0;

        while let Some(batch) = self.rx.recv().await {
            let batch_size = batch.len();
            for event in &batch {
                self.store.apply_event(event);
            }
            total_events += batch_size as u64;
            tracing::debug!(batch_size, total_events, "batch accumulated");
        }

        // recv() returns None when all senders are dropped — graceful shutdown
        warn!(
            total_events,
            "UsageAccumulator stopped — all senders dropped"
        );
    }
}

// ── Factory ───────────────────────────────────────────────────────────────────

pub fn create_ingestion_pipeline(
    capacity: usize,
    store: Arc<UsageStore>,
    rps_limit: u64,
) -> (EventIngester, UsageAccumulator) {
    let (tx, rx) = mpsc::channel(capacity);
    let rate_limiter = Arc::new(TokenBucket::new(rps_limit, rps_limit));
    let ingester = EventIngester::new(tx, rate_limiter);
    let accumulator = UsageAccumulator::new(rx, store);
    (ingester, accumulator)
}
