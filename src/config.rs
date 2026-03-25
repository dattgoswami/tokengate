use std::collections::HashMap;

use config::{Config, Environment, File};
use rust_decimal::Decimal;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct PricingTierConfig {
    pub cost_per_input_token: Decimal,
    pub cost_per_output_token: Decimal,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PricingConfig {
    pub models: HashMap<String, PricingTierConfig>,
}

impl PricingConfig {
    pub fn tier_for_model(&self, model: &str) -> Option<&PricingTierConfig> {
        self.models.get(model)
    }
}

#[derive(Debug, Deserialize)]
pub struct AppConfig {
    pub pricing: PricingConfig,
    pub port: u16,
    pub queue_capacity: usize,
    pub rate_limit_rps: u64,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            pricing: PricingConfig {
                models: HashMap::new(),
            },
            port: 3000,
            queue_capacity: 4096,
            rate_limit_rps: 1000,
        }
    }
}

/// Load configuration from `config/pricing.toml` with env var overrides.
/// Env vars use prefix `TOKENGATE` with `__` as separator:
/// e.g. `TOKENGATE__PORT=8080` overrides `port`.
pub fn load_config() -> anyhow::Result<AppConfig> {
    let cfg = Config::builder()
        .add_source(File::with_name("config/pricing").required(false))
        .add_source(Environment::with_prefix("TOKENGATE").separator("__"))
        .build()?;

    Ok(cfg.try_deserialize()?)
}
