use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

// ── API Key ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKey {
    pub id: Uuid,
    pub key_string: String, // "sk-tg-..." — the value clients present in Bearer header
    pub owner_id: String,
    pub created_at: DateTime<Utc>,
    pub is_active: bool,
}

impl ApiKey {
    pub fn new(owner_id: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            key_string: format!("sk-tg-{}", Uuid::new_v4().simple()),
            owner_id: owner_id.into(),
            created_at: Utc::now(),
            is_active: true,
        }
    }
}

/// Type alias for the key used in DashMap lookups. A newtype would be more
/// type-safe but aliases are sufficient for this scope.
pub type ApiKeyId = Uuid;

// ── Usage Event ───────────────────────────────────────────────────────────────

/// Raw event emitted by an API server for each API call.
/// Multiple events may arrive in a single batch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageEvent {
    pub api_key_id: ApiKeyId,
    pub model: String, // "claude-3-sonnet", "gpt-4-turbo"
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub timestamp: DateTime<Utc>,
    pub request_id: Uuid, // for deduplication in stretch goal
}

// ── Usage Bucket ──────────────────────────────────────────────────────────────

/// Accumulated usage per API key, stored in DashMap.
/// This is the compacted state — one entry per key.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UsageBucket {
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub request_count: u64,
    pub last_updated: Option<DateTime<Utc>>,
}

impl UsageBucket {
    pub fn from_event(event: &UsageEvent) -> Self {
        Self {
            model: event.model.clone(),
            input_tokens: event.input_tokens,
            output_tokens: event.output_tokens,
            request_count: 1,
            last_updated: Some(event.timestamp),
        }
    }

    pub fn add_event(&mut self, event: &UsageEvent) {
        // Last-model-seen wins for the 10h scope.
        // Multi-model support: group events by model, one bucket per model.
        self.model = event.model.clone();
        self.input_tokens += event.input_tokens;
        self.output_tokens += event.output_tokens;
        self.request_count += 1;
        self.last_updated = Some(
            event
                .timestamp
                .max(self.last_updated.unwrap_or(event.timestamp)),
        );
    }
}

// ── Invoice ───────────────────────────────────────────────────────────────────

/// Output of a billing run for one API key.
/// All costs are Decimal — never f64.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Invoice {
    pub api_key_id: ApiKeyId,
    pub billing_period: String, // "2024-01" — ISO month
    pub line_items: Vec<LineItem>,
    pub total_cost: Decimal,
    pub generated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LineItem {
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub input_cost: Decimal,
    pub output_cost: Decimal,
    pub subtotal: Decimal,
}

impl LineItem {
    pub fn new(
        model: String,
        input_tokens: u64,
        output_tokens: u64,
        cost_per_input: Decimal,
        cost_per_output: Decimal,
    ) -> Self {
        // Decimal arithmetic — exact, no IEEE 754 rounding errors
        let input_cost = cost_per_input * Decimal::from(input_tokens);
        let output_cost = cost_per_output * Decimal::from(output_tokens);
        let subtotal = input_cost + output_cost;
        Self {
            model,
            input_tokens,
            output_tokens,
            input_cost,
            output_cost,
            subtotal,
        }
    }
}

// ── Billing Result ─────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct BillingResult {
    pub invoices: Vec<Invoice>,
    pub count: usize,
    pub total_revenue: Decimal,
    pub billing_period: String,
    pub duration_ms: u64,
}

// ── Usage Summary ──────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct UsageSummary {
    pub total_keys: usize,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    /// Top consumers by total token count, sorted descending.
    pub top_consumers: Vec<(ApiKeyId, u64)>,
}
