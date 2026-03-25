use std::sync::Arc;

use dashmap::DashMap;
use uuid::Uuid;

use crate::domain::{ApiKey, ApiKeyId, UsageBucket, UsageEvent};

// ── Usage Store ───────────────────────────────────────────────────────────────
//
// DashMap<ApiKeyId, UsageBucket>:
//   Written by: UsageAccumulator background task (one writer per shard at a time)
//   Read by:    billing engine (par_iter, many concurrent readers across shards)
//   Read by:    GET /v1/usage/:id handlers (point reads)
//
// DashMap shards the map into N shards (default: num_cpus × 4).
// Each shard has its own RwLock. Read for key K locks only shard hash(K) % N.
// During billing (100% reads), all shards are read-locked by Rayon workers
// simultaneously — no inter-worker contention on different shards.

pub struct UsageStore {
    pub usage: DashMap<ApiKeyId, UsageBucket>,
}

impl UsageStore {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            usage: DashMap::new(),
        })
    }

    /// Concurrent-safe point read. Returns a clone to drop the shard read lock promptly.
    pub fn get_usage(&self, key_id: &ApiKeyId) -> Option<UsageBucket> {
        self.usage.get(key_id).map(|r| r.value().clone())
    }

    /// Apply one event to the accumulator.
    ///
    /// ⚡ Gotcha: `entry()` holds a shard write lock for the duration of the Entry guard.
    /// NEVER `.await` while an Entry guard is alive — it blocks the shard for other tasks.
    /// This method is sync-only for exactly that reason.
    pub fn apply_event(&self, event: &UsageEvent) {
        self.usage
            .entry(event.api_key_id)
            .and_modify(|b| b.add_event(event))
            .or_insert_with(|| UsageBucket::from_event(event));
        // Entry guard drops here — shard write lock released
    }

    pub fn len(&self) -> usize {
        self.usage.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.usage.is_empty()
    }

    #[allow(dead_code)]
    pub fn clear(&self) {
        self.usage.clear();
    }
}

// ── API Key Store ─────────────────────────────────────────────────────────────
//
// Two DashMaps:
//   keys:      Uuid → ApiKey   (primary store, for GET /v1/keys/:id)
//   key_index: key_string → Uuid  (secondary index, for auth header lookup)

pub struct ApiKeyStore {
    pub keys: DashMap<Uuid, ApiKey>,
    pub key_index: DashMap<String, Uuid>, // "sk-tg-..." → uuid
}

impl ApiKeyStore {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            keys: DashMap::new(),
            key_index: DashMap::new(),
        })
    }

    pub fn insert(&self, key: ApiKey) {
        let id = key.id;
        self.key_index.insert(key.key_string.clone(), id);
        self.keys.insert(id, key);
    }

    pub fn find_by_id(&self, id: &Uuid) -> Option<ApiKey> {
        self.keys.get(id).map(|r| r.value().clone())
    }

    pub fn find_by_key_string(&self, key_string: &str) -> Option<ApiKey> {
        let id = *self.key_index.get(key_string)?.value();
        self.find_by_id(&id)
    }

    /// Returns `Some(key)` only if the key exists AND `is_active == true`.
    pub fn authenticate(&self, key_string: &str) -> Option<ApiKey> {
        let key = self.find_by_key_string(key_string)?;
        if key.is_active {
            Some(key)
        } else {
            None
        }
    }
}
