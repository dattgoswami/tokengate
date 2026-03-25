# ── Stage 1: Build ────────────────────────────────────────────────────────────
FROM rust:1.76-slim-bullseye AS builder

RUN apt-get update && apt-get install -y pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*

WORKDIR /app

# Cache dependency compilation separately from source.
# Hybrid crate (lib.rs + main.rs): both dummy files MUST exist or cargo errors.
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src config \
    && echo 'fn main() {}' > src/main.rs \
    && echo '' > src/lib.rs \
    && echo '[models]' > config/pricing.toml
RUN cargo build --release
RUN rm src/main.rs src/lib.rs

# Copy real source + config; touch to force recompile
COPY src ./src
COPY config ./config
RUN touch src/main.rs src/lib.rs && cargo build --release

# ── Stage 2: Runtime ──────────────────────────────────────────────────────────
# Distroless: no shell, no package manager — minimal attack surface.
# cc-debian12 includes glibc for the Rust binary's dynamic linking.
FROM gcr.io/distroless/cc-debian12

WORKDIR /app
COPY --from=builder /app/target/release/tokengate .
COPY --from=builder /app/config ./config

ENV RUST_LOG=tokengate=info,tower_http=info
ENV PORT=3000
ENV APP_ENV=production

EXPOSE 3000

# Array form required — distroless has no shell to interpret string commands
ENTRYPOINT ["/app/tokengate"]
