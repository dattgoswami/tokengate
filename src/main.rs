mod billing;
mod config;
mod domain;
mod error;
mod ingest;
mod pricing;
mod rate_limit;
mod routes;
mod store;

use std::sync::Arc;

use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // ── Observability ─────────────────────────────────────────────────────────
    let is_production = std::env::var("APP_ENV").as_deref() == Ok("production");
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("tokengate=info,tower_http=debug"));

    let subscriber = tracing_subscriber::registry().with(filter);
    if is_production {
        subscriber
            .with(tracing_subscriber::fmt::layer().json())
            .init();
    } else {
        subscriber
            .with(tracing_subscriber::fmt::layer().pretty())
            .init();
    }

    // ── Configuration ─────────────────────────────────────────────────────────
    let cfg = config::load_config()?;
    pricing::validate_pricing(&cfg.pricing)?;
    tracing::info!(
        model_count = cfg.pricing.models.len(),
        "pricing config loaded"
    );

    // ── Storage ───────────────────────────────────────────────────────────────
    let usage_store = store::UsageStore::new();
    let key_store = store::ApiKeyStore::new();

    // ── Ingestion Pipeline ────────────────────────────────────────────────────
    let (ingester, accumulator) = ingest::create_ingestion_pipeline(
        cfg.queue_capacity,
        Arc::clone(&usage_store),
        cfg.rate_limit_rps,
    );

    tokio::spawn(async move { accumulator.run().await });

    // Start the token bucket refill background loop
    let rate_limiter = Arc::clone(&ingester.rate_limiter);
    tokio::spawn(async move { rate_limiter.start_refill_loop().await });

    // ── HTTP Server ───────────────────────────────────────────────────────────
    let state = routes::AppState {
        usage_store: Arc::clone(&usage_store),
        key_store: Arc::clone(&key_store),
        ingester,
        pricing: Arc::new(cfg.pricing),
    };

    let app = routes::build_router(state);
    let addr = format!("0.0.0.0:{}", cfg.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(port = cfg.port, "tokengate listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    tracing::info!("tokengate shutdown complete");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c    => tracing::info!("Ctrl+C received, shutting down"),
        _ = terminate => tracing::info!("SIGTERM received, shutting down"),
    }
}
