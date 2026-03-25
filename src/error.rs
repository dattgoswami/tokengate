use thiserror::Error;
use uuid::Uuid;

/// Errors arising from billing computation.
/// All variants are intentional domain API — some may only be used
/// in future extensions (e.g. UnknownModel in richer billing engines).
#[allow(dead_code)]
#[derive(Debug, Error)]
pub enum BillingError {
    #[error("no pricing tier for model: {0}")]
    UnknownModel(String),

    #[error("billing run failed: {0}")]
    Internal(String),

    #[error("invoice computation error for key {key_id}: {reason}")]
    InvoiceError { key_id: String, reason: String },

    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

#[allow(dead_code)]
#[derive(Debug, Error)]
pub enum IngestError {
    #[error("event channel closed — accumulator may have stopped")]
    ChannelClosed,

    #[error("event batch too large: {count} events exceeds limit {limit}")]
    BatchTooLarge { count: usize, limit: usize },

    #[error("rate limit exceeded for key {0}")]
    RateLimited(String),

    #[error("invalid event: {0}")]
    InvalidEvent(String),
}

#[allow(dead_code)]
#[derive(Debug, Error)]
pub enum KeyError {
    #[error("API key not found: {0}")]
    NotFound(Uuid),

    #[error("API key already exists: {0}")]
    AlreadyExists(String),

    #[error("API key is revoked: {0}")]
    Revoked(String),
}
