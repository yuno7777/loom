use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::config::TierConfig;

/// Micro-dollar scale factor (`1 USD = 1_000_000 micro-USD`) for exact lock-free atomic accounting.
const MICRO_USD_SCALE: f64 = 1_000_000.0;

/// Official `gemini-decision-1` pricing: `$0.10 / 1M` input tokens, `$0` output tokens.
pub const GEMINI_DECISION_INPUT_COST_PER_1M_USD: f64 = 0.10;
/// Amortized local CPU decision compute rate (~`$0.15 / vCPU-hr`).
pub const LOCAL_CPU_DECISION_COST_PER_MS_USD: f64 = 0.15 / (3_600.0 * 1_000.0);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageBreakdown {
    pub prompt_tokens: u64,
    pub cached_read_tokens: u64,
    pub cached_write_tokens: u64,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
}

impl UsageBreakdown {
    pub fn from_openai_json(body: &[u8], fallback_prompt: u64) -> Self {
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(body) else {
            return Self {
                prompt_tokens: fallback_prompt,
                ..Self::default()
            };
        };
        let Some(usage) = val.get("usage") else {
            return Self {
                prompt_tokens: fallback_prompt,
                ..Self::default()
            };
        };

        let prompt_tokens = usage
            .get("prompt_tokens")
            .or_else(|| usage.get("input_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(fallback_prompt);
        let completion_tokens = usage
            .get("completion_tokens")
            .or_else(|| usage.get("output_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let cached_read_tokens = usage
            .pointer("/prompt_tokens_details/cached_tokens")
            .or_else(|| usage.get("cache_read_input_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let cached_write_tokens = usage
            .get("cache_creation_input_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let reasoning_tokens = usage
            .pointer("/completion_tokens_details/reasoning_tokens")
            .or_else(|| usage.get("thoughts_token_count"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);

        Self {
            prompt_tokens,
            cached_read_tokens,
            cached_write_tokens,
            completion_tokens,
            reasoning_tokens,
        }
    }
}

/// 5-component unit-economics ledger separating measured spend from counterfactual savings (LOOM-COST-002).
#[derive(Debug, Clone, Default, Serialize)]
pub struct CostLedgerEntry {
    pub actual_upstream_usd: f64,
    pub retry_wasted_usd: f64,
    pub decision_plane_usd: f64,
    pub baseline_counterfactual_usd: f64,
    pub net_counterfactual_saved_usd: f64,
    pub cancellation_avoided_usd: f64,
}

impl CostLedgerEntry {
    pub fn compute(
        actual_tier: Option<&TierConfig>,
        baseline_tier: Option<&TierConfig>,
        usage: &UsageBreakdown,
        cache_hit: bool,
        decision_source: &str,
        decision_latency_ms: f64,
        retry_wasted_usd: f64,
    ) -> Self {
        let baseline_usd = baseline_tier
            .map(|t| t.compute_detailed_cost_usd(usage))
            .unwrap_or(0.0);

        let actual_upstream_usd = if cache_hit {
            0.0
        } else {
            actual_tier
                .map(|t| t.compute_detailed_cost_usd(usage))
                .unwrap_or(baseline_usd)
        };

        let decision_plane_usd = match decision_source {
            "cache" | "explicit_model" | "stage0_structural" => 0.0,
            "gemini_decision_1" => {
                (usage.prompt_tokens as f64 / 1_000_000.0) * GEMINI_DECISION_INPUT_COST_PER_1M_USD
            }
            "laya_local" | "onnx_local" => {
                decision_latency_ms.max(0.0) * LOCAL_CPU_DECISION_COST_PER_MS_USD
            }
            _ => {
                if decision_latency_ms > 5.0 {
                    decision_latency_ms * LOCAL_CPU_DECISION_COST_PER_MS_USD
                } else {
                    0.0
                }
            }
        };

        let total_real_spend = actual_upstream_usd + retry_wasted_usd + decision_plane_usd;
        let net_counterfactual_saved_usd = (baseline_usd - total_real_spend).max(0.0);

        Self {
            actual_upstream_usd,
            retry_wasted_usd,
            decision_plane_usd,
            baseline_counterfactual_usd: baseline_usd,
            net_counterfactual_saved_usd,
            cancellation_avoided_usd: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetAction {
    Allowed,
    SoftLimitDowngrade,
    HardLimitExceeded,
}

/// Real-time lock-free per-tenant spend tracker & budget enforcer in micro-USD (LOOM-COST-003).
#[derive(Default)]
pub struct TenantBudgetLedger {
    spend_micro_usd: DashMap<String, AtomicU64>,
}

impl TenantBudgetLedger {
    pub fn new() -> Self {
        Self {
            spend_micro_usd: DashMap::new(),
        }
    }

    pub fn record_spend_usd(&self, tenant_id: &str, amount_usd: f64) -> f64 {
        if amount_usd <= 0.0 {
            return self.current_spend_usd(tenant_id);
        }
        let delta = (amount_usd * MICRO_USD_SCALE).round() as u64;
        let entry = self
            .spend_micro_usd
            .entry(tenant_id.to_string())
            .or_insert_with(|| AtomicU64::new(0));
        let next = entry.fetch_add(delta, Ordering::Relaxed) + delta;
        next as f64 / MICRO_USD_SCALE
    }

    pub fn current_spend_usd(&self, tenant_id: &str) -> f64 {
        self.spend_micro_usd
            .get(tenant_id)
            .map(|v| v.load(Ordering::Relaxed) as f64 / MICRO_USD_SCALE)
            .unwrap_or(0.0)
    }

    /// Evaluates tenant spend against `soft_limit_usd` (default 80% of `hard_limit_usd`) and `hard_limit_usd`.
    pub fn evaluate_budget(
        &self,
        tenant_id: &str,
        soft_limit_usd: Option<f64>,
        hard_limit_usd: Option<f64>,
    ) -> BudgetAction {
        let current = self.current_spend_usd(tenant_id);
        if let Some(hard) = hard_limit_usd {
            if current >= hard {
                return BudgetAction::HardLimitExceeded;
            }
            let effective_soft = soft_limit_usd.unwrap_or(hard * 0.80);
            if current >= effective_soft {
                return BudgetAction::SoftLimitDowngrade;
            }
        } else if let Some(soft) = soft_limit_usd {
            if current >= soft {
                return BudgetAction::SoftLimitDowngrade;
            }
        }
        BudgetAction::Allowed
    }

    pub fn snapshot_usd(&self) -> std::collections::HashMap<String, f64> {
        self.spend_micro_usd
            .iter()
            .map(|e| {
                (
                    e.key().clone(),
                    e.value().load(Ordering::Relaxed) as f64 / MICRO_USD_SCALE,
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cost_ledger_separates_actual_decision_and_net_saved() {
        let small = TierConfig {
            upstream_url: "http://127.0.0.1:8081/v1/chat/completions".into(),
            model_id: "loom-local-small-8b".into(),
            input_cost_per_1m_usd: 0.05,
            cached_input_read_per_1m_usd: Some(0.0125),
            cached_input_write_per_1m_usd: None,
            output_cost_per_1m_usd: 0.10,
            reasoning_output_per_1m_usd: None,
            failover_chain: vec![],
            max_concurrency: 128,
            ttft_timeout_ms: None,
            provider: None,
            context_window: 32768,
            supports_vision: false,
            supports_audio: false,
            supports_tools: true,
            supports_json_schema: true,
            endpoints: vec![],
            kv_cache_affinity: false,
            kv_load_factor_threshold: 1.25,
            engine_probe_interval_secs: None,
            hedge_after_ms: None,
            max_hedge_ratio: 0.05,
        };
        let frontier = TierConfig {
            upstream_url: "http://127.0.0.1:8081/v1/chat/completions".into(),
            model_id: "loom-frontier-reasoning".into(),
            input_cost_per_1m_usd: 5.00,
            cached_input_read_per_1m_usd: Some(1.25),
            cached_input_write_per_1m_usd: None,
            output_cost_per_1m_usd: 15.00,
            reasoning_output_per_1m_usd: Some(15.00),
            failover_chain: vec![],
            max_concurrency: 128,
            ttft_timeout_ms: None,
            provider: None,
            context_window: 200000,
            supports_vision: true,
            supports_audio: true,
            supports_tools: true,
            supports_json_schema: true,
            endpoints: vec![],
            kv_cache_affinity: false,
            kv_load_factor_threshold: 1.25,
            engine_probe_interval_secs: None,
            hedge_after_ms: None,
            max_hedge_ratio: 0.05,
        };

        let usage = UsageBreakdown {
            prompt_tokens: 1000,
            cached_read_tokens: 500,
            cached_write_tokens: 0,
            completion_tokens: 500,
            reasoning_tokens: 200,
        };
        let entry = CostLedgerEntry::compute(
            Some(&small),
            Some(&frontier),
            &usage,
            false,
            "gemini_decision_1",
            10.0,
            0.0,
        );
        assert!(entry.actual_upstream_usd > 0.0);
        assert!((entry.decision_plane_usd - 0.0001).abs() < 1e-9);
        assert!(entry.net_counterfactual_saved_usd < entry.baseline_counterfactual_usd);
    }

    #[test]
    fn test_tenant_budget_soft_downgrade_and_hard_cap() {
        let ledger = TenantBudgetLedger::new();
        assert_eq!(
            ledger.evaluate_budget("t1", Some(0.80), Some(1.00)),
            BudgetAction::Allowed
        );
        ledger.record_spend_usd("t1", 0.85);
        assert_eq!(
            ledger.evaluate_budget("t1", Some(0.80), Some(1.00)),
            BudgetAction::SoftLimitDowngrade
        );
        ledger.record_spend_usd("t1", 0.20);
        assert_eq!(
            ledger.evaluate_budget("t1", Some(0.80), Some(1.00)),
            BudgetAction::HardLimitExceeded
        );
    }
}
