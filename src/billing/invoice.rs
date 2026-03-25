use chrono::Utc;
use uuid::Uuid;

use crate::config::PricingTierConfig;
use crate::domain::{Invoice, LineItem, UsageBucket};

// ── compute_invoice ───────────────────────────────────────────────────────────
//
// Pure function: takes owned/reference inputs, returns owned Invoice.
// No shared mutable state — safe to call from par_iter() without coordination.
// This is the fundamental requirement for Rayon parallelism: pure functions.

#[allow(dead_code)]
pub fn compute_invoice(
    key_id: Uuid,
    bucket: &UsageBucket,
    tier: &PricingTierConfig,
    period: &str,
) -> Invoice {
    let line_item = LineItem::new(
        bucket.model.clone(),
        bucket.input_tokens,
        bucket.output_tokens,
        tier.cost_per_input_token,
        tier.cost_per_output_token,
    );

    let total_cost = line_item.subtotal;

    Invoice {
        api_key_id: key_id,
        billing_period: period.to_string(),
        total_cost,
        line_items: vec![line_item],
        generated_at: Utc::now(),
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;

    #[test]
    fn invoice_decimal_arithmetic_exact() {
        // 666_666 * 0.000015 = 9.99999 exactly (not 9.999989... in f64)
        let bucket = UsageBucket {
            model: "claude-3-opus".to_string(),
            input_tokens: 666_666,
            output_tokens: 333_333,
            request_count: 100,
            last_updated: None,
        };
        let tier = PricingTierConfig {
            cost_per_input_token: dec!(0.000015),
            cost_per_output_token: dec!(0.000075),
        };

        let invoice = compute_invoice(Uuid::new_v4(), &bucket, &tier, "2024-01");

        let expected_input = dec!(0.000015) * Decimal::from(666_666u64);
        let expected_output = dec!(0.000075) * Decimal::from(333_333u64);
        let expected_total = expected_input + expected_output;

        assert_eq!(
            invoice.total_cost, expected_total,
            "Decimal arithmetic must be exact — no IEEE 754 rounding"
        );
    }

    #[test]
    fn invoice_zero_tokens_produces_zero_cost() {
        let bucket = UsageBucket {
            model: "claude-3-sonnet".to_string(),
            input_tokens: 0,
            output_tokens: 0,
            ..Default::default()
        };
        let tier = PricingTierConfig {
            cost_per_input_token: dec!(0.000003),
            cost_per_output_token: dec!(0.000015),
        };
        let invoice = compute_invoice(Uuid::new_v4(), &bucket, &tier, "2024-01");
        assert_eq!(invoice.total_cost, Decimal::ZERO);
    }
}
