# tokengate

API usage metering and billing server for LLM inference workloads. Tracks token consumption per API key, enforces rate limits, and computes invoices in parallel across all accounts.
---
It sits beside your application and answers the operational questions model providers do not answer for you directly: which customer, team, or job consumed tokens, how much usage should be attributed to each API key, and what should be billed or charged back at the end of a period. Your app still calls Anthropic or OpenAI directly; tokengate tracks usage events afterward, enforces ingestion limits, and computes invoices in parallel across all accounts.

The project is designed to demonstrate production-style backend patterns for AI infrastructure. It combines async ingestion, bounded queues, lock-free rate limiting, exact decimal arithmetic for money, and parallel billing computation in a small service with clear extension points.

## Why this project matters

As soon as an LLM-powered product moves beyond a prototype, usage tracking becomes a business problem as much as an engineering problem. Teams need to know who is consuming tokens, how to allocate costs across customers or internal orgs, how to prevent runaway usage, and how to turn raw usage data into exact invoices or chargeback reports.

tokengate focuses on that layer directly. It does not try to be a model gateway or payment processor. Instead, it acts as the internal accounting system for AI usage: event ingestion, per-key metering, rate control, reporting, and billing. That makes it a practical foundation for SaaS billing, internal AI platform cost allocation, agent profitability analysis, and budget enforcement in automated workflows.

## What tokengate is

tokengate is the **metering and billing layer** that sits between your application and whatever LLM API you are calling. You keep paying Anthropic or OpenAI directly — tokengate is the internal system that answers: *who in your org used what, and what do we charge them for it?*

It does not proxy requests or intercept traffic. Your application calls the LLM directly, then reports token usage to tokengate after each inference call. At billing time, tokengate computes exact-arithmetic invoices for every registered key.

```
Your app  ──→  LLM API (Anthropic / OpenAI)     ← you pay them directly
    │
    └──→  POST /v1/events  ──→  tokengate        ← tracks who used what
                                     │
                                     └──→  POST /v1/billing/run  ──→  Vec<Invoice>
```

---

## Table of contents

- [Use cases](#use-cases)
- [Architecture](#architecture)
- [Core functionalities](#core-functionalities)
- [Quick start](#quick-start)
- [Configuration](#configuration)
- [API reference](#api-reference)
- [Error reference](#error-reference)
- [Data model](#data-model)
- [Capabilities and limitations](#capabilities-and-limitations)
- [The key architectural insight](#the-key-architectural-insight)
- [Design decisions](#design-decisions)
- [Testing](#testing)
- [Extending](#extending)

---

## Use cases

### 1. SaaS product with per-customer billing

You build a product — a code assistant, doc summarizer, or customer support bot — on top of Claude or GPT-4. Every customer gets an API key via `POST /v1/keys`. Their app sends usage events after each inference call. At month end, `POST /v1/billing/run` produces one invoice per customer, ready to feed into Stripe or any payment processor.

```
Customer A's app  →  POST /v1/events (1M input + 500K output tokens)  →  Invoice: $10.50
Customer B's app  →  POST /v1/events (200K input + 100K output tokens) →  Invoice:  $2.10
```

### 2. Internal cost allocation across teams

A company runs a shared AI platform. Engineering, Data Science, and Product each get their own key. `GET /v1/reports/summary` shows the top consumers by token volume. Finance runs `POST /v1/billing/run` each month to produce a chargeback report — no payment processor involved, just internal showback with exact figures.

### 3. Agent orchestration cost tracking

An AI agent system (e.g. a `ferrum-relay`-style task router) spins up sub-agents that each make LLM calls. Each sub-agent carries a `Bearer sk-tg-...` key tied to the parent job. After the job completes, query `GET /v1/usage/:key_id` to know the exact token cost of that specific job — useful for per-job profitability analysis and routing decisions.

### 4. Developer API as a product

You expose an API to external developers. They get issued `sk-tg-` keys. tokengate enforces `rate_limit_rps = 1000` globally — when the token bucket is empty, `POST /v1/events` returns `429` instead of silently queuing work. At billing time, `POST /v1/billing/run` computes invoices for every developer key in a single parallel pass.

### 5. Budget enforcement in CI/CD pipelines

Before merging, a CI job runs an LLM-powered test suite. Each run gets a dedicated key. After the run completes, the pipeline calls `GET /v1/usage/:key_id` and fails if token consumption exceeds a configured threshold — catching runaway prompt loops before they reach production and rack up charges.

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

## Core functionalities

| Functionality | How it works in the code |
|---|---|
| **API key issuance** | `POST /v1/keys` → `ApiKey::new(owner_id)` generates `sk-tg-<uuid>`. Stored in two `DashMap`s: primary `Uuid → ApiKey` for lookups by ID, secondary `key_string → Uuid` for O(1) auth header resolution. |
| **Bearer token auth** | Tower middleware in `routes/mod.rs` extracts the `Authorization: Bearer` header, calls `key_store.authenticate()`, and injects the resolved `ApiKey` into request extensions. The handler never sees an unauthenticated request. |
| **Usage event ingestion** | `POST /v1/events` accepts batches up to 1000 events. The rate limiter (lock-free `AtomicU64` CAS token bucket) is checked first. Events are sent into a bounded `mpsc::channel(queue_capacity)`. The caller receives `{"accepted": N}` as soon as events are enqueued — accumulation is async. |
| **Async accumulation** | A single background `UsageAccumulator` task drains the channel and calls `store.apply_event()`, which uses `DashMap::entry()` to upsert a `UsageBucket` per key. The background task never blocks HTTP handlers. |
| **Point usage query** | `GET /v1/usage/:key_id` acquires a read lock on one DashMap shard, clones the `UsageBucket`, and returns immediately. No contention with other shards. |
| **Parallel billing** | `POST /v1/billing/run` → `spawn_blocking` → `rayon::par_iter()` over all `UsageBucket`s → `compute_invoice()` per key → `Vec<Invoice>`. Each invoice line item uses exact `Decimal` arithmetic — never `f64`. |
| **Revenue summary** | `GET /v1/reports/summary` → parallel reduce for aggregate token totals + `par_sort_unstable_by` for top-10 consumers by volume. Also runs inside `spawn_blocking`. |
| **Exact money math** | `rust_decimal` is used for all cost fields. `cost_per_input_token * Decimal::from(input_tokens)` is exact. All cost values serialize as JSON strings (`"10.500000"`, not `10.5`) to prevent IEEE 754 precision loss on the client. |
| **Backpressure** | The bounded `mpsc` channel is the backpressure valve. When the accumulator falls behind, the channel fills and `POST /v1/events` suspends rather than consuming unbounded memory. On a 30-second timeout it returns `503`. |
| **Rate limiting** | A global `TokenBucket` (single `AtomicU64`, CAS retry loop) deducts one token per event in the batch. Refilled at `rate_limit_rps` tokens/second by a background task. No mutex on the hot path. |

---

## Quick start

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
- Provides backpressure via a bounded channel — sheds load gracefully rather than consuming unbounded memory
- Computes per-account invoices in parallel using exact decimal arithmetic
- Produces aggregate usage summaries with ranked consumer lists

### Known gaps

These are deliberate scope decisions, not oversights. Each has a clear path to production-readiness.

| Gap | Why it matters | Path to fixing |
|---|---|---|
| **In-memory state only** | A process restart wipes all API keys, usage buckets, and accumulated data. | Add a durable backend (Postgres, Redis). The stores are injected via `AppState` — swap the `DashMap` impl behind an `Arc<dyn UsageStore>` trait. |
| **Single model per key** | `UsageBucket` stores one `model` field — last-seen wins. A key that uses both `claude-3-opus` and `gpt-4-turbo` collapses into one model's pricing at billing time. | Change `UsageBucket` to `HashMap<String, (u64, u64)>` — one `(input, output)` accumulator per model name. |
| **Global rate limit only** | One token bucket for all traffic. You cannot give key A 100 RPS and key B 10 RPS. | Store a `DashMap<ApiKeyId, Arc<TokenBucket>>` in `ApiKeyStore` and look up the per-key bucket in the auth middleware. |
| **No event deduplication** | `request_id` is captured on each `UsageEvent` but never checked. Retry logic in the caller will double-count tokens. | Add a `HashSet<Uuid>` (or Redis `SETNX`) on `request_id` before accumulation. |
| **No billing period snapshots** | `billing_period` is a free-form label. Running billing twice produces identical invoice sets from the same live state — not two delta invoices. | Store period-end snapshots or keep raw events in an append-only log and aggregate per period on read. |
| **No key revocation endpoint** | `is_active` exists on `ApiKey` and is checked during auth, but there is no `PATCH /v1/keys/:id` endpoint to deactivate or rotate a key via HTTP. | Add a key management endpoint — the `is_active` field and `authenticate()` check are already wired. |
| **No metrics export** | Unknown models are silently skipped by `filter_map` in the billing engine. No Prometheus, StatsD, or CloudWatch metrics are emitted for queue depth, billing duration, or skipped models. | Add the `metrics` crate. Instrument `ingest_batch` (queue depth), `engine::run` (duration, skipped count), and `try_consume` (rate limit hits). |
| **No multi-tenancy isolation** | All keys share a single `DashMap`. `POST /v1/billing/run` iterates over every key in the store regardless of ownership. | Add an `org_id` field to `ApiKey` and filter the billing iteration by org. |

### What tokengate is not

- **Not a payment processor** — it computes what is owed; it does not charge a card or integrate with Stripe directly.
- **Not a proxy** — it does not intercept LLM requests. Your application must explicitly report usage via `POST /v1/events` after each call.
- **Not streaming-aware** — token counts for streamed responses must be tallied client-side before reporting.
- **Not a distributed system** — no replication, no consensus, no shared state across multiple instances.

---

## The key architectural insight

The design decision worth understanding is the **three-pool separation**:

```
HTTP I/O  (Tokio async pool — N threads, work-stealing)
    │
    │  spawn_blocking()          ← bridge: async → blocking
    ▼
Blocking pool  (Tokio — up to 512 threads, elastic)
    │
    │  rayon::par_iter()         ← fan-out: one thread per DashMap shard
    ▼
Rayon compute pool  (M threads, work-stealing)
    compute_invoice() per account, embarrassingly parallel
```

Rayon's `par_iter()` is synchronous and CPU-blocking. If called directly inside an `async fn`, it occupies a Tokio worker thread for the entire duration of the billing run. Under load — when all worker threads are blocked on billing — the Tokio event loop stalls and the service stops processing new HTTP requests. This is a latent deadlock that only appears at production traffic levels.

tokengate solves this **structurally**. `engine::run()` is a plain synchronous function. It cannot be called from `async` code without going through `spawn_blocking` first — the type system enforces it. The billing handler in `routes/billing.rs` is the only call site, and it always goes through the bridge:

```rust
let invoices = tokio::task::spawn_blocking(move || {
    // On a blocking thread now — Rayon is safe to call.
    engine::run(&store, &pricing, &period)
})
.await?;
```

The result is that a full billing run across thousands of accounts does not affect HTTP latency for concurrent event ingestion or usage queries — the three pools are completely independent.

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
