use std::collections::HashMap;
use std::sync::Arc;

use axum::http::header::AUTHORIZATION;
use axum::http::HeaderValue;
use axum_test::TestServer;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde_json::{json, Value};
use uuid::Uuid;

use tokengate::{
    config::{PricingConfig, PricingTierConfig},
    domain::ApiKey,
    ingest::create_ingestion_pipeline,
    routes::{build_router, AppState},
    store::{ApiKeyStore, UsageStore},
};

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Builds an isolated server with in-memory pricing (no file I/O in tests).
async fn test_app() -> (TestServer, Arc<ApiKeyStore>, String) {
    let usage_store = UsageStore::new();
    let key_store = ApiKeyStore::new();

    // Seed one test API key
    let api_key = ApiKey::new("test-owner");
    let key_string = api_key.key_string.clone();
    key_store.insert(api_key);

    let (ingester, accumulator) = create_ingestion_pipeline(256, Arc::clone(&usage_store), 100_000);
    tokio::spawn(async move { accumulator.run().await });

    let mut models = HashMap::new();
    models.insert(
        "claude-3-sonnet".to_string(),
        PricingTierConfig {
            cost_per_input_token: dec!(0.000003),
            cost_per_output_token: dec!(0.000015),
        },
    );
    let pricing = Arc::new(PricingConfig { models });

    let state = AppState {
        usage_store: Arc::clone(&usage_store),
        key_store: Arc::clone(&key_store),
        ingester,
        pricing,
    };

    let server = TestServer::new(build_router(state)).unwrap();
    (server, key_store, key_string)
}

fn bearer(key: &str) -> HeaderValue {
    HeaderValue::from_str(&format!("Bearer {key}")).unwrap()
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_health_endpoint() {
    let (server, _, _) = test_app().await;

    let resp = server.get("/health").await;
    resp.assert_status_ok();
    // axum-test 15.x: assert_json checks for exact equality
    resp.assert_json(&json!({ "status": "ok", "service": "tokengate" }));
}

#[tokio::test]
async fn test_ingest_events_requires_auth() {
    let (server, _, _) = test_app().await;

    let resp = server
        .post("/v1/events")
        .json(&json!({ "events": [] }))
        .await;

    resp.assert_status(axum::http::StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_billing_run_computes_correct_total() {
    let (server, _, key_string) = test_app().await;
    let api_key_id = Uuid::new_v4();

    // Ingest: 1,000,000 input + 500,000 output for claude-3-sonnet
    // Expected total: 1_000_000 * 0.000003 + 500_000 * 0.000015
    //               = 3.000000 + 7.500000 = 10.500000  (exact Decimal)
    server
        .post("/v1/events")
        .add_header(AUTHORIZATION, bearer(&key_string))
        .json(&json!({
            "events": [{
                "api_key_id": api_key_id,
                "model": "claude-3-sonnet",
                "input_tokens": 1_000_000u64,
                "output_tokens": 500_000u64,
                "timestamp": "2024-01-15T12:00:00Z",
                "request_id": Uuid::new_v4()
            }]
        }))
        .await
        .assert_status_ok();

    // Give the accumulator a moment to process the batch
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let billing_resp = server
        .post("/v1/billing/run")
        .add_header(AUTHORIZATION, bearer(&key_string))
        .json(&json!({ "billing_period": "2024-01" }))
        .await;

    billing_resp.assert_status_ok();

    let body: Value = billing_resp.json();

    // rust_decimal serializes as a JSON string — parse and assert exact equality
    let total_revenue: Decimal = body["total_revenue"]
        .as_str()
        .expect("total_revenue must be a JSON string (Decimal serializes as string)")
        .parse()
        .expect("must parse as Decimal");

    assert_eq!(
        total_revenue,
        dec!(10.5),
        "billing total must be exactly dec!(10.5), got {total_revenue}"
    );
    assert!(
        body["count"].as_u64().unwrap() >= 1,
        "expected at least one invoice"
    );
}

#[tokio::test]
async fn test_usage_accumulates_correctly() {
    let (server, _, key_string) = test_app().await;
    let api_key_id = Uuid::new_v4();

    // Two batches for the same key — usage must accumulate
    for _ in 0..2 {
        server
            .post("/v1/events")
            .add_header(AUTHORIZATION, bearer(&key_string))
            .json(&json!({
                "events": [{
                    "api_key_id": api_key_id,
                    "model": "claude-3-sonnet",
                    "input_tokens": 100_000u64,
                    "output_tokens": 50_000u64,
                    "timestamp": "2024-01-15T12:00:00Z",
                    "request_id": Uuid::new_v4()
                }]
            }))
            .await
            .assert_status_ok();
    }

    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let resp = server
        .get(&format!("/v1/usage/{api_key_id}"))
        .add_header(AUTHORIZATION, bearer(&key_string))
        .await;

    resp.assert_status_ok();
    let body: Value = resp.json();
    // 2 × 100,000 = 200,000 total input tokens
    assert_eq!(
        body["input_tokens"].as_u64().unwrap(),
        200_000,
        "input tokens must accumulate across batches"
    );
}

#[tokio::test]
async fn test_unknown_api_key_unauthorized() {
    let (server, _, _) = test_app().await;

    let resp = server
        .post("/v1/billing/run")
        .add_header(
            AUTHORIZATION,
            HeaderValue::from_static("Bearer sk-tg-invalid"),
        )
        .json(&json!({ "billing_period": "2024-01" }))
        .await;

    resp.assert_status(axum::http::StatusCode::UNAUTHORIZED);
}
