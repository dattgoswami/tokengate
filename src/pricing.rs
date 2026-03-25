use rust_decimal::Decimal;

use crate::config::PricingConfig;
use crate::domain::{LineItem, UsageBucket};

// ── Priceable Trait ───────────────────────────────────────────────────────────

/// Polymorphic pricing: different usage types compute their cost differently.
/// For this scope, `UsageBucket` is the only impl.
/// Stretch: add `SubscriptionBucket` with a flat monthly fee.
pub trait Priceable {
    fn model_name(&self) -> &str;

    fn compute_line_item(&self, pricing: &PricingConfig) -> Option<LineItem>;

    #[allow(dead_code)]
    fn compute_cost(&self, pricing: &PricingConfig) -> Decimal {
        self.compute_line_item(pricing)
            .map(|li| li.subtotal)
            .unwrap_or(Decimal::ZERO)
    }
}

impl Priceable for UsageBucket {
    fn model_name(&self) -> &str {
        &self.model
    }

    fn compute_line_item(&self, pricing: &PricingConfig) -> Option<LineItem> {
        let tier = pricing.tier_for_model(self.model_name())?;
        Some(LineItem::new(
            self.model.clone(),
            self.input_tokens,
            self.output_tokens,
            tier.cost_per_input_token,
            tier.cost_per_output_token,
        ))
    }
}

// ── Startup Validation ────────────────────────────────────────────────────────

/// Validate that all pricing tiers use positive values.
/// Called at startup — fail fast if pricing.toml has a typo.
pub fn validate_pricing(pricing: &PricingConfig) -> anyhow::Result<()> {
    use rust_decimal_macros::dec;
    for (model, tier) in &pricing.models {
        anyhow::ensure!(
            tier.cost_per_input_token > dec!(0),
            "pricing: {model} cost_per_input_token must be > 0"
        );
        anyhow::ensure!(
            tier.cost_per_output_token > dec!(0),
            "pricing: {model} cost_per_output_token must be > 0"
        );
    }
    Ok(())
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PricingTierConfig;
    use rust_decimal_macros::dec;
    use std::collections::HashMap;

    fn test_pricing() -> PricingConfig {
        let mut models = HashMap::new();
        models.insert(
            "claude-3-sonnet".to_string(),
            PricingTierConfig {
                cost_per_input_token: dec!(0.000003),
                cost_per_output_token: dec!(0.000015),
            },
        );
        PricingConfig { models }
    }

    #[test]
    fn compute_cost_exact_decimal() {
        let pricing = test_pricing();
        let bucket = UsageBucket {
            model: "claude-3-sonnet".to_string(),
            input_tokens: 1_000_000,
            output_tokens: 500_000,
            ..Default::default()
        };
        let cost = bucket.compute_cost(&pricing);
        // 1_000_000 * 0.000003 + 500_000 * 0.000015 = 3.000000 + 7.500000 = 10.500000
        assert_eq!(cost, dec!(10.5), "expected exact Decimal result");
    }

    #[test]
    fn unknown_model_returns_none() {
        let pricing = test_pricing();
        let bucket = UsageBucket {
            model: "unknown-model".to_string(),
            input_tokens: 100,
            output_tokens: 50,
            ..Default::default()
        };
        assert!(bucket.compute_line_item(&pricing).is_none());
    }

    #[test]
    fn validate_pricing_rejects_zero_cost() {
        let mut models = HashMap::new();
        models.insert(
            "bad-model".to_string(),
            PricingTierConfig {
                cost_per_input_token: dec!(0),
                cost_per_output_token: dec!(0.000015),
            },
        );
        let bad = PricingConfig { models };
        assert!(validate_pricing(&bad).is_err());
    }
}
