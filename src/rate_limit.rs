use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::time;

// ── Token Bucket ──────────────────────────────────────────────────────────────
//
// Lock-free rate limiter using AtomicU64 and a CAS retry loop.
//
// Algorithm (from SDI rate limiting chapter):
//   - Bucket starts with `capacity` tokens
//   - Each request batch consumes `cost` tokens via try_consume()
//   - A background task calls refill() once per second to restore tokens
//   - When tokens < cost, the request is rejected (429)
//
// Why AtomicU64 over Mutex<u64>:
//   - Hot path: try_consume is called on every POST /v1/events
//   - AtomicU64 CAS is lock-free — no thread is ever suspended waiting for a lock
//   - Under high concurrency, a Mutex serializes all threads; CAS retries are rare

pub struct TokenBucket {
    tokens: AtomicU64,
    capacity: u64,
    refill_rate: u64, // tokens added per second
}

impl TokenBucket {
    pub fn new(capacity: u64, refill_rate: u64) -> Self {
        Self {
            tokens: AtomicU64::new(capacity),
            capacity,
            refill_rate,
        }
    }

    /// Attempt to consume `count` tokens atomically.
    ///
    /// Uses `compare_exchange_weak` (CAS): reads current value, computes new value,
    /// swaps atomically only if current hasn't changed. On spurious failure (ARM),
    /// retries — this is correct in a retry loop.
    pub fn try_consume(&self, count: u64) -> bool {
        let mut current = self.tokens.load(Ordering::Relaxed);
        loop {
            if current < count {
                return false;
            }
            match self.tokens.compare_exchange_weak(
                current,
                current - count,
                Ordering::AcqRel,  // success: acquire-release for memory ordering
                Ordering::Relaxed, // failure: just need the current value for retry
            ) {
                Ok(_) => return true,
                Err(v) => current = v, // another thread modified; retry with fresh value
            }
        }
    }

    /// Refill tokens up to capacity. Called by the background refill task.
    ///
    /// Called from a single background task (no concurrent writers to tokens here),
    /// so a simple store after saturating add is correct.
    pub fn refill(&self, add: u64) {
        let current = self.tokens.load(Ordering::Relaxed);
        let new = (current + add).min(self.capacity);
        self.tokens.store(new, Ordering::Relaxed);
    }

    /// How many tokens are currently available (snapshot).
    #[allow(dead_code)]
    pub fn available(&self) -> u64 {
        self.tokens.load(Ordering::Relaxed)
    }

    /// Start the background token refill loop. Spawn via `tokio::spawn`.
    /// The Arc ensures the bucket outlives the spawned task.
    pub async fn start_refill_loop(self: Arc<Self>) {
        let mut interval = time::interval(Duration::from_secs(1));
        loop {
            interval.tick().await;
            self.refill(self.refill_rate);
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consume_within_capacity_succeeds() {
        let bucket = TokenBucket::new(100, 100);
        assert!(bucket.try_consume(50));
        assert_eq!(bucket.available(), 50);
    }

    #[test]
    fn consume_exceeds_capacity_fails() {
        let bucket = TokenBucket::new(10, 10);
        assert!(!bucket.try_consume(11));
        assert_eq!(bucket.available(), 10); // unchanged
    }

    #[test]
    fn refill_caps_at_capacity() {
        let bucket = TokenBucket::new(100, 100);
        bucket.try_consume(80);
        assert_eq!(bucket.available(), 20);
        bucket.refill(200); // would overflow without min()
        assert_eq!(bucket.available(), 100);
    }

    #[test]
    fn full_drain_then_refill() {
        let bucket = TokenBucket::new(5, 5);
        assert!(bucket.try_consume(5));
        assert!(!bucket.try_consume(1)); // empty
        bucket.refill(5);
        assert!(bucket.try_consume(5)); // back to full
    }
}
