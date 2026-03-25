# tokengate

API usage metering and billing server. Tracks every token consumed per API key, enforces rate limits, and runs embarrassingly-parallel invoice computation. The financial plumbing behind every developer API.

---

## Architecture

```
POST /v1/events      ──→ [mpsc channel(4096)] ──→ UsageAccumulator (background task)
                                                        │
                                              DashMap<ApiKeyId, UsageBucket>
                                              (sharded RwLock — no single Mutex bottleneck)

GET  /v1/usage/:id   ──→ DashMap read (one shard lock, no contention)

POST /v1/billing/run ──→ spawn_blocking ──→ [rayon par_iter over DashMap] ──→ Vec<Invoice>
GET  /v1/reports     ──→ spawn_blocking ──→ [rayon par_iter: token totals]  ──→ UsageSummary

POST /v1/keys        ──→ ApiKeyStore (Arc<DashMap>)
GET  /v1/keys/:id    ──→ ApiKeyStore lookup
```

**Three separate thread pools — zero interference:**
- Tokio async pool: HTTP I/O (GET/POST handlers, channel sends)
- Tokio blocking pool: `spawn_blocking` bridge from async to Rayon
- Rayon pool: CPU-bound billing computation (par_iter over all accounts)

---

## Running locally

```bash
cargo run
# Reads config/pricing.toml, starts on http://localhost:3000
```

With overrides:

```bash
PORT=8080 RUST_LOG=debug cargo run
```

---

## Running with Docker

```bash
docker build -t tokengate:local .
docker run -d -p 3000:3000 tokengate:local
curl http://localhost:3000/health
```

---

## API

### Health check

```bash
curl http://localhost:3000/health
# {"status":"ok","service":"tokengate"}
```

### Create an API key

```bash
curl -X POST http://localhost:3000/v1/keys \
  -H 'Content-Type: application/json' \
  -d '{"owner_id":"my-org"}'
# {"id":"<uuid>","key_string":"sk-tg-...","owner_id":"my-org","is_active":true,...}
```

### Ingest usage events

```bash
curl -X POST http://localhost:3000/v1/events \
  -H 'Content-Type: application/json' \
  -H 'Authorization: Bearer sk-tg-...' \
  -d '{
    "events": [{
      "api_key_id": "<uuid>",
      "model": "claude-3-sonnet",
      "input_tokens": 1000000,
      "output_tokens": 500000,
      "timestamp": "2024-01-15T12:00:00Z",
      "request_id": "<uuid>"
    }]
  }'
# {"accepted":1}
```

### Query usage for a key

```bash
curl http://localhost:3000/v1/usage/<key-uuid> \
  -H 'Authorization: Bearer sk-tg-...'
# {"model":"claude-3-sonnet","input_tokens":1000000,"output_tokens":500000,...}
```

### Run billing

```bash
curl -X POST http://localhost:3000/v1/billing/run \
  -H 'Content-Type: application/json' \
  -H 'Authorization: Bearer sk-tg-...' \
  -d '{"billing_period":"2024-01"}'
# {
#   "invoices": [{
#     "api_key_id": "...",
#     "billing_period": "2024-01",
#     "line_items": [{"model":"claude-3-sonnet","input_tokens":1000000,...,"subtotal":"10.500000"}],
#     "total_cost": "10.500000"   ← string, not float (rust_decimal exact arithmetic)
#   }],
#   "count": 1,
#   "total_revenue": "10.500000",
#   "duration_ms": 0
# }
```

### Usage summary

```bash
curl http://localhost:3000/v1/reports/summary \
  -H 'Authorization: Bearer sk-tg-...'
# {"total_keys":1,"total_input_tokens":1000000,"total_output_tokens":500000,"top_consumers":[...]}
```

---

## Design decisions

| ADR | Decision | Rationale |
|-----|----------|-----------|
| ADR-001 | Tokio multi-threaded | I/O concurrency for ingestion; `spawn_blocking` bridge to Rayon |
| ADR-002 | axum 0.7 | Tower middleware enables auth layer; extractors are compile-time type-safe |
| ADR-003 | `mpsc::channel(4096)` bounded | Backpressure: full queue → 503, not OOM (DDIA Ch.11 bounded log) |
| ADR-004 | DashMap (sharded) | `N×4` shards vs single Mutex — no read contention during billing (DDIA Ch.1) |
| ADR-005 | Rayon par_iter | Embarrassingly parallel per-account invoicing; separate from Tokio pool |
| ADR-006 | rust_decimal | IEEE 754 float rounding corrupts invoices; `dec!(0.000003)` is exact |
| ADR-007 | thiserror + anyhow | Typed domain errors; double-`?` for `spawn_blocking` JoinError |
| ADR-008 | serde + Decimal as string | Decimal serializes as `"10.500000"` (string), not `10.5` (lossy float) |
| ADR-009 | config crate + TOML | Layered config; env vars override file (e.g. `TOKENGATE__PORT=8080`) |
| ADR-010 | tracing + JSON in prod | Structured logs with billing fields for CloudWatch Insights queries |

---

## Environment variables

| Variable | Default | Description |
|----------|---------|-------------|
| `PORT` | `3000` | TCP port |
| `QUEUE_CAPACITY` | `4096` | Event channel capacity (backpressure limit) |
| `RUST_LOG` | `tokengate=info,tower_http=debug` | Tracing filter |
| `APP_ENV` | _(unset)_ | Set to `production` for JSON structured logs |
| `TOKENGATE__PORT` | — | Override port via env (config crate convention) |
| `TOKENGATE__RATE_LIMIT_RPS` | `1000` | Token bucket refill rate (events/sec) |

---

## Tests

```bash
cargo test
# Unit tests:        9 passed (pricing, rate_limit, billing/invoice)
# Integration tests: 5 passed (health, auth, billing total, usage accumulation, bad key)

# Verify exact decimal arithmetic
cargo test test_billing_run_computes_correct_total -- --nocapture
```
