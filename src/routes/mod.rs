pub mod billing;
pub mod events;
pub mod keys;
pub mod reports;
pub mod usage;

use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use tower::ServiceBuilder;
use tower_http::{cors::CorsLayer, timeout::TimeoutLayer, trace::TraceLayer};

use crate::{
    config::PricingConfig,
    error::{BillingError, IngestError, KeyError},
    ingest::EventIngester,
    store::{ApiKeyStore, UsageStore},
};

// ── AppState ──────────────────────────────────────────────────────────────────
//
// Shared across all handlers. Must implement Clone — axum clones per request.
// All heavy types behind Arc — Clone is cheap (just increments the refcount).

#[derive(Clone)]
pub struct AppState {
    pub usage_store: Arc<UsageStore>,
    pub key_store: Arc<ApiKeyStore>,
    pub ingester: EventIngester, // contains Arc<TokenBucket> — already cheap to clone
    pub pricing: Arc<PricingConfig>,
}

// ── Error → HTTP Response ─────────────────────────────────────────────────────

impl IntoResponse for BillingError {
    fn into_response(self) -> Response {
        let (status, msg) = match &self {
            BillingError::UnknownModel(_) => (StatusCode::UNPROCESSABLE_ENTITY, self.to_string()),
            BillingError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, self.to_string()),
            BillingError::InvoiceError { .. } => {
                (StatusCode::INTERNAL_SERVER_ERROR, self.to_string())
            }
            BillingError::Json(_) => (StatusCode::BAD_REQUEST, self.to_string()),
        };
        (status, Json(serde_json::json!({ "error": msg }))).into_response()
    }
}

impl IntoResponse for IngestError {
    fn into_response(self) -> Response {
        let (status, msg) = match &self {
            IngestError::ChannelClosed => (StatusCode::SERVICE_UNAVAILABLE, self.to_string()),
            IngestError::BatchTooLarge { .. } => (StatusCode::PAYLOAD_TOO_LARGE, self.to_string()),
            IngestError::RateLimited(_) => (StatusCode::TOO_MANY_REQUESTS, self.to_string()),
            IngestError::InvalidEvent(_) => (StatusCode::BAD_REQUEST, self.to_string()),
        };
        (status, Json(serde_json::json!({ "error": msg }))).into_response()
    }
}

impl IntoResponse for KeyError {
    fn into_response(self) -> Response {
        let (status, msg) = match &self {
            KeyError::NotFound(_) => (StatusCode::NOT_FOUND, self.to_string()),
            KeyError::AlreadyExists(_) => (StatusCode::CONFLICT, self.to_string()),
            KeyError::Revoked(_) => (StatusCode::FORBIDDEN, self.to_string()),
        };
        (status, Json(serde_json::json!({ "error": msg }))).into_response()
    }
}

// ── Auth Middleware ───────────────────────────────────────────────────────────
//
// Checks the Authorization: Bearer <key> header on every authenticated route.
// On success: inserts the ApiKey into request extensions for handlers to extract.
// On failure: returns 401 before the handler runs.

pub async fn auth_middleware(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let key_str = req
        .headers()
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));

    match key_str {
        Some(ks) => match state.key_store.authenticate(ks) {
            Some(key) => {
                req.extensions_mut().insert(key);
                next.run(req).await
            }
            None => (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "error": "invalid or revoked API key" })),
            )
                .into_response(),
        },
        None => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "missing Authorization header" })),
        )
            .into_response(),
    }
}

// ── Router ────────────────────────────────────────────────────────────────────

pub fn build_router(state: AppState) -> Router {
    // Routes that require a valid API key
    let authenticated = Router::new()
        .route("/v1/events", post(events::ingest_events))
        .route("/v1/usage/:key_id", get(usage::get_usage))
        .route("/v1/billing/run", post(billing::run_billing))
        .route("/v1/reports/summary", get(reports::usage_summary))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));

    // Public routes — no auth required
    let public = Router::new()
        .route("/health", get(health))
        .route("/v1/keys", post(keys::create_key))
        .route("/v1/keys/:id", get(keys::get_key));

    Router::new()
        .merge(authenticated)
        .merge(public)
        .with_state(state)
        .layer(
            ServiceBuilder::new()
                .layer(TraceLayer::new_for_http())
                .layer(TimeoutLayer::new(Duration::from_secs(30)))
                .layer(CorsLayer::permissive()),
        )
}

async fn health() -> impl IntoResponse {
    Json(serde_json::json!({ "status": "ok", "service": "tokengate" }))
}
