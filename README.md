# tokengate

API usage metering and billing server for LLM inference workloads. Tracks token consumption per API key, enforces rate limits, and computes invoices in parallel across all accounts.

tokengate is the **billing layer** that sits alongside your application — it does not proxy inference requests. Your application calls the LLM directly, then reports token usage to tokengate. At billing time, tokengate computes exact-arithmetic invoices for every registered key.

---

## Table of contents

- [Use cases](#use-cases)
- [Architecture](#architecture)
- [Getting started](#getting-started)
- [Configuration](#configuration)
- [API reference](#api-reference)
- [Error reference](#error-reference)
- [Data model](#data-model)
- [Capabilities and limitations](#capabilities-and-limitations)
- [Design decisions](#design-decisions)
- [Testing](#testing)
- [Extending](#extending)

---

## Use cases

**Multi-tenant SaaS on LLMs** — Issue one API key per customer. Your application reports usage after each inference call. Run billing at month end to produce a `Vec<Invoice>` ready to feed into Stripe or any payment processor.

**Internal team cost allocation** — Issue one key per team or cost centre. Use `GET /v1/reports/summary` to see top consumers by token volume and `POST /v1/billing/run` to generate internal chargeback reports.

**AI agent job attribution** — Each agent job carries a dedicated key. Query `GET /v1/usage/:key_id` after the job completes to get the exact token cost for that run — useful for per-job profitability analysis.

**Developer API with quota enforcement** — Issue keys to external developers. The global rate limiter enforces a ceiling on ingestion throughput. Keys that exceed the limit receive `429 Too Many Requests` rather than silently overloading the accumulator.

---

## Architecture

```
                          ┌─────────────────────────────────────────────────────┐
                          │                  tokengate process                  │
                          │                                                     │
  POST /v1/events ───────►│ rate limiter (AtomicU64 CAS)                       │
                          │        │                                            │
                          │        ▼                                            │
                          │ mpsc::channel(queue_capacity)  ◄── backpressure    │
                          │        │                                            │
                          │        ▼                                            │
                          │ UsageAccumulator (background task)                 │
                          │        │  apply_event()                             │
                          │        ▼                                            │
                          │ DashMap<ApiKeyId, UsageBucket>                     │
                          │  (N×4 shards, per-shard RwLock)                    │
                          │        │                                            │
  GET  /v1/usage/:id ────►│        │ shard read lock (one shard only)          │
                          │        │                                            │
  POST /v1/billing/run ──►│ spawn_blocking ──► rayon::par_iter()               │
  GET  /v1/reports/summary│   (blocking pool)      (compute pool)              │
                          │                                                     │
  POST /v1/keys      ─────┼──► ApiKeyStore (DashMap, two-map index)            │
  GET  /v1/keys/:id  ─────┘                                                    │
                          └─────────────────────────────────────────────────────┘
```

**Three separate thread pools — no cross-pool interference:**

| Pool | Managed by | Work |
|---|---|---|
| Async I/O | Tokio (N = CPU count) | HTTP handlers, channel sends, graceful shutdown |
| Blocking | Tokio (up to 512 threads, elastic) | `spawn_blocking` bridge to Rayon |
| Compute | Rayon (M = CPU count, work-stealing) | Per-account invoice computation, parallel reduce |

Rayon's `par_iter()` is CPU-blocking. Calling it directly from an `async fn` would starve Tokio's I/O workers under load. The `spawn_blocking` bridge in `routes/billing.rs` and `routes/reports.rs` makes this separation structural — it cannot be bypassed accidentally.

---

## Getting started

### Prerequisites

- Rust 1.76+ (`rustup update stable`)
- Docker (optional)

### Run locally

```bash
cargo run
# Reads config/pricing.toml, starts on http://localhost:3000
```

Override any config value via environment variable:

```bash
TOKENGATE__PORT=8080 TOKENGATE__RATE_LIMIT_RPS=500 cargo run
```

Enable debug logging:

```bash
RUST_LOG=tokengate=debug,tower_http=debug cargo run
```

### Run with Docker

```bash
docker build -t tokengate:local .
docker run -d -p 3000:3000 tokengate:local

# Verify
curl http://localhost:3000/health
# {"status":"ok","service":"tokengate"}
```

The Docker image uses a distroless base (`gcr.io/distroless/cc-debian12`). There is no shell inside the container. The binary is built with `lto = "thin"`, `opt-level = 3`, and `strip = "symbols"`.

### End-to-end smoke test

```bash
# 1. Create a key
KEY=$(curl -s -X POST http://localhost:3000/v1/keys \
  -H 'Content-Type: application/json' \
  -d '{"owner_id":"acme"}' | jq -r '.key_string')

KEY_ID=$(curl -s -X POST http://localhost:3000/v1/keys \
  -H 'Content-Type: application/json' \
  -d '{"owner_id":"acme"}' | jq -r '.id')

# 2. Report usage
curl -s -X POST http://localhost:3000/v1/events \
  -H 'Content-Type: application/json' \
  -H "Authorization: Bearer $KEY" \
  -d "{\"events\":[{
    \"api_key_id\":\"$KEY_ID\",
    \"model\":\"claude-3-sonnet\",
    \"input_tokens\":1000000,
    \"output_tokens\":500000,
    \"timestamp\":\"$(date -u +%Y-%m-%dT%H:%M:%SZ)\",
    \"request_id\":\"$(uuidgen | tr '[:upper:]' '[:lower:]')\"
  }]}"
# {"accepted":1}

# 3. Query usage
curl -s http://localhost:3000/v1/usage/$KEY_ID \
  -H "Authorization: Bearer $KEY"

# 4. Run billing
curl -s -X POST http://localhost:3000/v1/billing/run \
  -H 'Content-Type: application/json' \
  -H "Authorization: Bearer $KEY" \
  -d '{"billing_period":"2024-01"}'
# total_cost: "10.500000" (exact — 1M*0.000003 + 500K*0.000015)
```

---

## Configuration

Configuration is loaded from `config/pricing.toml` at startup. Any field can be overridden with an environment variable using the prefix `TOKENGATE__` and `__` as the separator.

### config/pricing.toml

```toml
port           = 3000
queue_capacity = 4096    # bounded channel depth; full channel → 503 on POST /v1/events
rate_limit_rps = 1000    # global token bucket refill rate (events per second)

[pricing.models.claude-3-opus]
cost_per_input_token  = "0.000015"
cost_per_output_token = "0.000075"

[pricing.models.claude-3-sonnet]
cost_per_input_token  = "0.000003"
cost_per_output_token = "0.000015"

[pricing.models.claude-3-haiku]
cost_per_input_token  = "0.00000025"
cost_per_output_token = "0.00000125"

[pricing.models.gpt-4-turbo]
cost_per_input_token  = "0.00001"
cost_per_output_token = "0.00003"
```

All cost values are `rust_decimal::Decimal` — quoted strings in TOML to preserve exact representation. Never use bare floats for monetary values.

Startup validates that every pricing tier has `cost_per_input_token > 0` and `cost_per_output_token > 0`. The process exits immediately on misconfiguration.

### Environment variables

| Variable | Default | Description |
|---|---|---|
| `TOKENGATE__PORT` | `3000` | TCP listen port |
| `TOKENGATE__QUEUE_CAPACITY` | `4096` | Depth of the ingestion channel. Controls backpressure threshold. |
| `TOKENGATE__RATE_LIMIT_RPS` | `1000` | Global token bucket refill rate. Applies across all keys. |
| `APP_ENV` | _(unset)_ | Set to `production` to enable JSON-structured logs (for CloudWatch, Datadog, etc.) |
| `RUST_LOG` | `tokengate=info,tower_http=info` | Tracing filter. Supports per-crate levels, e.g. `tokengate=debug`. |

---

## API reference

All responses are JSON. Authenticated routes require `Authorization: Bearer <key_string>` on every request. The key string has the format `sk-tg-<32 hex chars>`.

The global request timeout is **30 seconds**.

---

### Health check

```
GET /health
```

No authentication required.

**Response `200`**
```json
{
  "status": "ok",
  "service": "tokengate"
}
```

---

### Create API key

```
POST /v1/keys
```

No authentication required. Intended for bootstrapping — in production, gate this behind your own admin auth layer.

**Request body**
```json
{
  "owner_id": "acme-corp"
}
```

| Field | Type | Description |
|---|---|---|
| `owner_id` | string | Arbitrary identifier for the key owner (team, customer, org). |

**Response `201`**
```json
{
  "id": "550e8400-e29b-41d4-a716-446655440000",
  "key_string": "sk-tg-a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4",
  "owner_id": "acme-corp",
  "created_at": "2024-01-15T12:00:00Z",
  "is_active": true
}
```

Store `key_string` securely — it is the credential presented in every subsequent request. `id` is the UUID used for usage queries and event reporting.

---

### Get API key

```
GET /v1/keys/:id
```

No authentication required.

**Path parameter:** `id` — UUID of the key.

**Response `200`** — same shape as the create response.

**Response `404`**
```json
{ "error": "API key not found: 550e8400-e29b-41d4-a716-446655440000" }
```

---

### Ingest usage events

```
POST /v1/events
Authorization: Bearer <key_string>
```

Reports a batch of token usage events. The call returns as soon as events are enqueued — accumulation happens asynchronously in the background.

**Request body**
```json
{
  "events": [
    {
      "api_key_id": "550e8400-e29b-41d4-a716-446655440000",
      "model": "claude-3-sonnet",
      "input_tokens": 1000,
      "output_tokens": 500,
      "timestamp": "2024-01-15T12:00:00Z",
      "request_id": "7c9e6679-7425-40de-944b-e07fc1f90ae7"
    }
  ]
}
```

| Field | Type | Description |
|---|---|---|
| `api_key_id` | UUID string | Must match a registered key. |
| `model` | string | Must match a key in `pricing.models`. Events with unknown models are ingested and accumulated but produce no invoice line item during billing. |
| `input_tokens` | u64 | Prompt tokens for this request. |
| `output_tokens` | u64 | Completion tokens for this request. |
| `timestamp` | RFC 3339 string | Wall-clock time of the inference call. |
| `request_id` | UUID string | Intended for deduplication. Currently stored but not enforced — duplicate `request_id`s are accumulated. |

**Batch limits:** Maximum 1000 events per request. Exceeding this returns `413`.

**Rate limiting:** The global token bucket deducts one token per event in the batch. When the bucket is empty, the entire batch is rejected with `429`. The bucket refills at `rate_limit_rps` tokens per second.

**Backpressure:** If the accumulator is behind and the internal channel is full (depth = `queue_capacity`), this endpoint suspends until space is available or the 30-second timeout is reached. On timeout, the request returns `503`.

**Response `200`**
```json
{ "accepted": 1 }
```

---

### Query usage

```
GET /v1/usage/:key_id
Authorization: Bearer <key_string>
```

Returns the accumulated token usage for the given key. This is a live snapshot — it reflects all events accumulated since server start.

**Path parameter:** `key_id` — UUID of the key to query.

**Response `200`**
```json
{
  "model": "claude-3-sonnet",
  "input_tokens": 1000000,
  "output_tokens": 500000,
  "request_count": 42,
  "last_updated": "2024-01-15T12:05:00Z"
}
```

**Note:** `model` reflects the last model seen for this key. If a key has reported events for multiple models, only the most recent model name is stored. See [Capabilities and limitations](#capabilities-and-limitations).

**Response `404`** — key has no accumulated usage (or does not exist).

---

### Run billing

```
POST /v1/billing/run
Authorization: Bearer <key_string>
```

Computes invoices for all registered keys using the current accumulated usage. Computation runs in parallel across all accounts via Rayon.

**Request body**
```json
{
  "billing_period": "2024-01"
}
```

| Field | Type | Description |
|---|---|---|
| `billing_period` | string | Free-form label attached to all invoices (e.g. `"2024-01"`, `"Q1-2024"`). Not used for any date filtering. |

**Response `200`**
```json
{
  "count": 2,
  "total_revenue": "12.600000",
  "billing_period": "2024-01",
  "duration_ms": 3,
  "invoices": [
    {
      "api_key_id": "550e8400-e29b-41d4-a716-446655440000",
      "billing_period": "2024-01",
      "total_cost": "10.500000",
      "generated_at": "2024-01-31T23:59:59Z",
      "line_items": [
        {
          "model": "claude-3-sonnet",
          "input_tokens": 1000000,
          "output_tokens": 500000,
          "input_cost": "3.000000",
          "output_cost": "7.500000",
          "subtotal": "10.500000"
        }
      ]
    }
  ]
}
```

All cost fields are JSON strings, not numbers. This is intentional: JSON `number` is IEEE 754 double-precision, which cannot represent `0.000003` exactly. Deserialize with a decimal-aware library (e.g. `rust_decimal`, Python's `decimal.Decimal`, Java's `BigDecimal`).

Keys with no accumulated usage or whose model is not present in `pricing.toml` produce no invoice.

**Response `422`** — a model name in the store has no pricing tier configured.

---

### Usage summary

```
GET /v1/reports/summary
Authorization: Bearer <key_string>
```

Returns aggregate token totals and the top 10 consumers by token volume. Computation runs in parallel via Rayon.

**Response `200`**
```json
{
  "total_keys": 42,
  "total_input_tokens": 98000000,
  "total_output_tokens": 34000000,
  "top_consumers": [
    ["550e8400-e29b-41d4-a716-446655440000", 5000000],
    ["7c9e6679-7425-40de-944b-e07fc1f90ae7", 3200000]
  ]
}
```

`top_consumers` is a list of `[api_key_id, total_tokens]` pairs sorted descending by `input_tokens + output_tokens`, truncated at 10 entries.

---

## Error reference

All error responses have the shape `{ "error": "<message>" }`.

| Status | Condition |
|---|---|
| `400 Bad Request` | Malformed JSON body or invalid event field |
| `401 Unauthorized` | Missing `Authorization` header, or key string not recognized / inactive |
| `403 Forbidden` | Key exists but has been revoked |
| `404 Not Found` | Key UUID does not exist |
| `409 Conflict` | Key already exists (future deduplication path) |
| `413 Payload Too Large` | Event batch exceeds 1000 events |
| `422 Unprocessable Entity` | Unknown model in billing run |
| `429 Too Many Requests` | Global rate limit exceeded |
| `500 Internal Server Error` | Billing task panicked or invoice computation error |
| `503 Service Unavailable` | Ingestion channel closed (accumulator stopped) or channel full under sustained load |

---

## Data model

```
ApiKey
  id:          UUID           — primary key, used in event reporting and usage queries
  key_string:  String         — "sk-tg-<32 hex>" — Bearer credential
  owner_id:    String         — arbitrary label (team, customer, org)
  created_at:  DateTime<Utc>
  is_active:   bool

UsageEvent (inbound, not persisted)
  api_key_id:   UUID
  model:        String        — must match a pricing.toml key for billing
  input_tokens: u64
  output_tokens: u64
  timestamp:    DateTime<Utc>
  request_id:   UUID          — stored, not deduplicated in this version

UsageBucket (accumulated state, one per ApiKeyId in DashMap)
  model:         String       — last model seen for this key
  input_tokens:  u64          — cumulative since server start
  output_tokens: u64          — cumulative since server start
  request_count: u64
  last_updated:  DateTime<Utc>

Invoice (output of billing run, one per key with usage)
  api_key_id:      UUID
  billing_period:  String
  total_cost:      Decimal     — serialized as string
  line_items:      Vec<LineItem>
  generated_at:    DateTime<Utc>

LineItem
  model:         String
  input_tokens:  u64
  output_tokens: u64
  input_cost:    Decimal       — serialized as string
  output_cost:   Decimal       — serialized as string
  subtotal:      Decimal       — serialized as string
```

---

## Capabilities and limitations

### What tokengate does

- Issues API keys and authenticates Bearer tokens on every protected route
- Accepts batched usage events and accumulates them asynchronously without blocking the HTTP layer
- Enforces a global ingestion rate limit with a lock-free token bucket
- Provides backpressure via a bounded channel — the system sheds load gracefully rather than consuming unbounded memory
- Computes per-account invoices in parallel using exact decimal arithmetic
- Produces aggregate usage summaries with ranked consumer lists

### Known limitations

**In-memory state only.** All usage data, API keys, and accumulated buckets are held in process memory. A process restart wipes all state. For production use, the `UsageStore` and `ApiKeyStore` need a durable backend (Postgres, Redis, etc.).

**Single model per key.** `UsageBucket` stores one model name — the last model seen. A key that reports events for both `claude-3-opus` and `gpt-4-turbo` will only produce a single invoice line item at the per-token price of whichever model was seen last. To support mixed-model usage, the bucket structure needs to become `HashMap<model, (input_tokens, output_tokens)>`.

**Global rate limit only.** The token bucket is shared across all keys. There is no per-key quota or tiered rate limiting.

**No event deduplication.** `request_id` is captured on each event but never checked for duplicates. Retry logic in the caller will double-count tokens.

**Billing runs against current state, not a period snapshot.** `billing_period` is a label only. Running billing twice in the same period produces two identical invoice sets from the same accumulated state, not two delta invoices.

**No key management operations.** There is no endpoint to deactivate, rotate, or delete a key. The `is_active` field exists in the domain model and is checked during authentication, but no HTTP interface exposes it.

---

## Design decisions

| ADR | Decision | Rationale |
|---|---|---|
| ADR-001 | Tokio multi-threaded runtime | Work-stealing across CPU cores for I/O concurrency; `spawn_blocking` bridge gives clean separation from Rayon |
| ADR-002 | axum 0.7 | Tower middleware stack enables auth as a composable layer; extractors are compile-time type-checked |
| ADR-003 | `mpsc::channel(queue_capacity)` bounded | Full channel returns `503` instead of growing unbounded memory under load (bounded log pattern from DDIA §11) |
| ADR-004 | DashMap with N×4 shards | Per-shard `RwLock` means billing reads (par_iter) and event writes (apply_event) contend only within the same shard, not across the whole map |
| ADR-005 | Rayon `par_iter` inside `spawn_blocking` | Rayon is CPU-blocking; calling it directly from an async fn starves Tokio workers under load. `spawn_blocking` puts it on the blocking thread pool where it cannot affect the async event loop |
| ADR-006 | `rust_decimal` for all costs | IEEE 754 double-precision cannot represent `0.000003` exactly. A single month of billing with `f64` accumulates rounding errors in the cents range. `rust_decimal` is base-10 exact |
| ADR-007 | `thiserror` for domain errors, `anyhow` for application errors | Typed variants let routes map errors to specific HTTP status codes; `anyhow` for startup and config where recovery is not possible |
| ADR-008 | Decimal serialized as JSON string | JSON `number` is double-precision — round-tripping `"10.500000"` through a JSON number loses precision. Clients must parse cost fields as strings into a decimal-aware type |
| ADR-009 | `config` crate with layered sources | File provides sensible defaults; environment variables override without rebuilding the image. Env var convention: `TOKENGATE__FIELD` with `__` separator |
| ADR-010 | `tracing` with JSON in production | Structured fields (`invoice_count`, `duration_ms`, `billing_period`) are queryable in CloudWatch Insights, Datadog, or any log aggregator that parses JSON |

---

## Testing

```bash
# All tests
cargo test

# Unit tests only (pricing arithmetic, rate limiter, invoice computation)
cargo test --lib

# Integration tests only (HTTP layer, auth, billing end-to-end)
cargo test --test integration

# Verify exact decimal arithmetic with output
cargo test test_billing_run_computes_correct_total -- --nocapture
```

**Test coverage:**

| Suite | Tests | What they cover |
|---|---|---|
| `pricing::tests` | 3 | Exact decimal cost computation, unknown model handling, zero-cost validation |
| `billing::invoice::tests` | 2 | Exact arithmetic (`666_666 * 0.000015 = 9.99999`), zero-token edge case |
| `rate_limit::tests` | 4 | Consume within capacity, reject over capacity, refill cap, drain-then-refill cycle |
| `tests/integration` | 5 | Health endpoint, auth enforcement, billing total correctness, usage accumulation across batches, invalid key rejection |

The integration tests spin up a full in-process server with `axum_test::TestServer`. No mocks — the same `AppState`, DashMap, channel, and Rayon billing path used in production.

---

## Extending

### Add a new pricing model

Add a stanza to `config/pricing.toml`:

```toml
[pricing.models.claude-3-5-sonnet]
cost_per_input_token  = "0.000003"
cost_per_output_token = "0.000015"
```

No code changes required. The `PricingConfig` loader deserializes the `models` map dynamically. Startup validation will confirm the new tier has positive costs.

### Add a new model via environment variable

```bash
TOKENGATE__PRICING__MODELS__MY_MODEL__COST_PER_INPUT_TOKEN=0.000005 \
TOKENGATE__PRICING__MODELS__MY_MODEL__COST_PER_OUTPUT_TOKEN=0.000020 \
cargo run
```

### Persist state across restarts

Replace the `DashMap`-backed `UsageStore` and `ApiKeyStore` with implementations backed by Postgres or Redis. The stores are passed to all handlers via `AppState` — swapping the concrete type behind an `Arc` is the intended extension point.

### Add per-key rate limits

The `TokenBucket` is currently instantiated once in `create_ingestion_pipeline`. To support per-key limits, store a `DashMap<ApiKeyId, Arc<TokenBucket>>` in `ApiKeyStore` and look up the appropriate bucket in the auth middleware or event handler.
